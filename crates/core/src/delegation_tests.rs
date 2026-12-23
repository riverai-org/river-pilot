use anyhow::Result;
use serde_json::json;
use uuid::Uuid;

use crate::{
    delegation::{Caller, PeerEvent, PeerKind, RequestState, WatchScope},
    model::{Delegation, Placement, RuntimeEvent, Status, Workspace},
    store::Store,
};

fn thread(store: &mut Store) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Task",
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

fn family(store: &mut Store) -> Result<(String, String)> {
    let parent = thread(store)?;
    let child = thread(store)?;
    let warp = store.create_warp("Family")?;
    store.assign_warp(&parent, Some(&warp.id))?;
    store.assign_warp(&child, Some(&warp.id))?;
    store.delegate(&child, &parent)?;
    Ok((parent, child))
}

fn accept(store: &mut Store, id: &str, caller: Caller) -> Result<String> {
    let (message, _) =
        store.enqueue_request(id, "Do work".into(), Vec::new(), Vec::new(), caller, None)?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":"Do work"}]}}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    Ok(message.id)
}

fn notify(store: &mut Store, id: &str) -> Result<()> {
    let input_id = store.thread(id)?.request_id;
    store.event(&json!({"kind":"notification","threadId":id,"inputId":input_id,"item":{
        "id":Uuid::new_v4().to_string(),"threadId":id,"kind":"assistant","state":"complete","text":"Work ready for review"
    }}))?;
    Ok(())
}

#[test]
fn only_human_replies_alert_and_thread_replies_name_their_caller() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let worker = thread(&mut store)?;
    let caller = thread(&mut store)?;
    for (item, request) in [
        ("human-final", Caller::User),
        (
            "peer-final",
            Caller::Thread {
                thread: caller.clone(),
            },
        ),
    ] {
        let input = accept(&mut store, &worker, request)?;
        store.event(&json!({"kind":"item","threadId":worker,"item":{
            "id":item,"threadId":worker,"kind":"assistant","state":"complete","text":"Done"
        }}))?;
        let mut reply = json!({"kind":"reply","threadId":worker,"inputId":input,"itemId":item});
        store.address_reply(&worker, &mut reply)?;
        store.event(&reply)?;
        let alert = store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
        let stored = store.transcript_page(&worker, None)?["items"]
            .as_array()
            .and_then(|items| items.iter().find(|stored| stored["id"] == item).cloned())
            .expect("reply item is stored");
        if item == "human-final" {
            assert_eq!(alert.map(|alert| alert.id).as_deref(), Some(item));
            assert!(store.thread(&worker)?.unread);
            assert_eq!(stored["reply"], true);
            assert!(stored.get("to").is_none());
            store.set_unread(&worker, false)?;
        } else {
            assert!(alert.is_none(), "a thread-called reply must not alert");
            assert!(!store.thread(&worker)?.unread);
            assert!(stored.get("reply").is_none());
            assert_eq!(stored["to"], caller);
        }
    }
    let mut thread = store.thread(&worker)?;
    assert!(matches!(
        store.current_caller(&worker)?,
        Some(Caller::Thread { .. })
    ));
    thread.peer_only = true;
    thread.active_turn = true;
    thread.status = Status::Running;
    store.save_thread(&thread)?;
    let mut reply =
        json!({"kind":"reply","threadId":worker,"inputId":thread.request_id,"itemId":"later"});
    store.address_reply(&worker, &mut reply)?;
    assert!(
        reply.get("to").is_none(),
        "a peer-only turn after the request completed answers no caller"
    );
    Ok(())
}

#[test]
fn restart_resume_preserves_the_interrupted_caller() -> Result<()> {
    for human in [false, true] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (parent, child) = family(&mut store)?;
        let caller = if human {
            Caller::User
        } else {
            Caller::Thread {
                thread: parent.clone(),
            }
        };
        let original = accept(&mut store, &child, caller.clone())?;
        drop(store);
        let mut store = Store::open(root.path())?;
        assert_eq!(store.thread(&child)?.status, Status::Disconnected);
        store.take_peers(&parent, None)?;
        let (message, _) = store.enqueue_resume(&child, Uuid::new_v4().to_string())?;
        assert_eq!(message.from.as_deref(), (!human).then_some(parent.as_str()));
        // The recovery's delivery releases the queue the restart paused
        // (`Agent::release_queue`) before it claims: a claim lifts no pause.
        store.unpause_queue(&child)?;
        store.claim_queued(&child, Some(&message.id))?;
        store.event(&json!({"kind":"modelItem","threadId":child,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":message.prompt}]}}))?;
        store.event(&json!({"kind":"status","threadId":child,"status":"running","turn":true}))?;
        assert_eq!(store.current_caller(&child)?, Some(caller));
        assert!(
            store
                .enqueue_resume(&child, Uuid::new_v4().to_string())
                .is_err()
        );
        store.set_unread(&child, false)?;
        store.event(&json!({"kind":"item","threadId":child,"item":{"id":"resumed-final","threadId":child,"kind":"assistant","state":"complete","text":"Work completed"}}))?;
        store.event(&json!({"kind":"reply","threadId":child}))?;
        assert!(!store.thread(&child)?.unread);
        assert_eq!(notify(&mut store, &child).is_ok(), human);
        assert_eq!(store.thread(&child)?.unread, human);
        assert_eq!(store.human_recipient(&child)?, human);
        assert!(store.human_attention(&child, Status::Waiting)?);
        store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
        let results = store.take_peers(&parent, None)?.0;
        assert_eq!(results.len(), usize::from(!human));
        if !human {
            // The interrupted request stayed open across the restart and gets the result.
            assert_eq!(results[0].request_id.as_deref(), Some(original.as_str()));
            assert_eq!(results[0].kind, PeerKind::Result);
        }
    }
    Ok(())
}

#[test]
fn a_team_request_from_an_older_build_opens_and_resumes_as_the_users() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store)?;
    let original = accept(&mut store, &id, Caller::User)?;
    let (later, _) = store.enqueue_request(
        &id,
        "Later".into(),
        Vec::new(),
        Vec::new(),
        Caller::User,
        None,
    )?;
    // As a build with Team agents stored a teammate's messages to a
    // published agent: one in the turn that was running, one queued.
    store.conn.execute(
        "UPDATE requests SET body=json_set(body,'$.caller',json_object('kind','team','conversation','c-1')) WHERE thread_id=?1",
        [&id],
    )?;
    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(store.thread(&id)?.status, Status::Disconnected);
    let team = Caller::Team {
        conversation: "c-1".into(),
    };
    let active = store.requests(&id, RequestState::Active)?;
    assert_eq!(active.len(), 1);
    assert_eq!(
        (active[0].id.as_str(), &active[0].caller),
        (original.as_str(), &team)
    );
    let queued = store.requests(&id, RequestState::Queued)?;
    assert_eq!(queued.len(), 1);
    assert_eq!(
        (queued[0].id.as_str(), &queued[0].caller),
        (later.id.as_str(), &team)
    );
    assert_eq!(store.current_caller(&id)?, Some(team));
    // Nothing answers a teammate any more: the user is told.
    assert!(store.human_recipient(&id)?);
    assert!(store.human_attention(&id, Status::Disconnected)?);
    let (message, _) = store.enqueue_resume(&id, Uuid::new_v4().to_string())?;
    assert_eq!(message.from, None);
    store.claim_queued(&id, Some(&message.id))?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":message.prompt}]}}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    assert_eq!(store.current_caller(&id)?, Some(Caller::User));
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":"resumed-final","threadId":id,"kind":"assistant","state":"complete","text":"Work completed"}}))?;
    store.event(&json!({"kind":"reply","threadId":id}))?;
    notify(&mut store, &id)?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    assert_eq!(
        request_state(&store, &id, &original)?,
        RequestState::Completed
    );
    Ok(())
}

#[test]
fn child_self_retirement_waits_for_parent_acceptance() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    store.retire_after_reply(&child)?;
    assert!(store.retire_after_reply(&parent).is_err());
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    let ready = store.thread(&child)?;
    assert_eq!(ready.placement, Placement::Active);
    assert_eq!(ready.delegation, Some(Delegation::ResultReady));
    assert!(ready.retire_on_idle);
    assert!(store.finish_delegation(&child, Some("unrelated")).is_err());
    assert_eq!(store.take_peers(&parent, None)?.0.len(), 1);
    let retired = store.finish_delegation(&child, Some(&parent))?;
    assert_eq!(retired.placement, Placement::Retired);
    assert_eq!(retired.delegation, Some(Delegation::Finished));
    assert!(!retired.retire_on_idle);
    assert_eq!(retired.parent.as_deref(), Some(parent.as_str()));
    Ok(())
}

#[test]
fn finished_family_can_dissolve_and_retire_without_deleting_work() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("demo.txt");
    fs_err::write(&file, "demo work")?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let warp = store.thread(&parent)?.warp.unwrap();
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    store.event(&json!({"kind":"item","threadId":child,"item":{"id":"child-final","threadId":child,"kind":"assistant","state":"complete","text":"Demo files are ready"}}))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    store.take_peers(&parent, None)?;
    store.finish_delegation(&child, Some(&parent))?;
    accept(&mut store, &parent, Caller::User)?;
    let operation =
        serde_json::from_value::<crate::warps::WarpOp>(json!({"op":"dissolve","warp":warp}))?;
    let crate::warps::WarpOp::Dissolve { warp } = operation else {
        panic!("wrong warp operation");
    };
    assert_eq!(store.delete_warp(&warp)?.len(), 2);
    assert!(store.delete_warp(&warp)?.is_empty());
    assert!(store.warps()?.is_empty());
    assert_eq!(
        store.thread(&child)?.parent.as_deref(),
        Some(parent.as_str())
    );
    store.retire_after_reply(&parent)?;
    assert_eq!(store.thread(&child)?.placement, Placement::Retired);
    store.event(&json!({"kind":"status","threadId":parent,"status":"idle"}))?;
    for id in [&parent, &child] {
        let thread = store.thread(id)?;
        assert_eq!(thread.placement, Placement::Retired);
        assert!(thread.warp.is_none());
    }
    assert_eq!(fs_err::read_to_string(file)?, "demo work");
    assert!(!store.snapshot()?["items"].as_array().unwrap().is_empty());
    Ok(())
}

#[test]
fn pending_reviews_only_include_settled_unaccepted_children() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let (other_parent, other_child) = family(&mut store)?;
    accept(&mut store, &parent, Caller::User)?;
    for (owner, id) in [(&parent, &child), (&other_parent, &other_child)] {
        accept(
            &mut store,
            id,
            Caller::Thread {
                thread: owner.clone(),
            },
        )?;
    }
    assert!(store.pending_reviews(&parent)?.is_empty());
    for id in [&child, &other_child] {
        store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    }
    store.take_peers(&parent, None)?;
    assert_eq!(store.pending_reviews(&parent)?, vec![child.clone()]);
    assert!(!store.has_pending_peers(&parent)?);
    store.event(&json!({"kind":"status","threadId":child,"status":"running"}))?;
    assert!(store.pending_reviews(&parent)?.is_empty());
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    store.event(&json!({"kind":"status","threadId":parent,"status":"failed"}))?;
    assert_eq!(store.thread(&parent)?.status, Status::Failed);
    assert!(store.thread(&parent)?.unread);
    assert_eq!(store.pending_reviews(&parent)?, vec![child.clone()]);
    store.finish_delegation(&child, Some(&parent))?;
    assert!(store.pending_reviews(&parent)?.is_empty());
    assert_eq!(store.pending_reviews(&other_parent)?, vec![other_child]);
    Ok(())
}

#[test]
fn notification_unread_follows_the_caller_not_the_parent_or_pending_children() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(&mut store, &parent, Caller::User)?;
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    let reply = |id: &str| json!({"kind":"reply","threadId":id});
    store.event(&reply(&child))?;
    assert!(notify(&mut store, &child).is_err());
    assert!(
        !store.thread(&child)?.unread,
        "parent-addressed replies do not notify the human"
    );
    store.event(&json!({"kind":"status","threadId":parent,"status":"idle"}))?;
    assert_eq!(store.thread(&parent)?.status, Status::Delegating);
    store.event(&reply(&parent))?;
    assert!(!store.thread(&parent)?.unread);
    notify(&mut store, &parent)?;
    assert!(
        store.thread(&parent)?.unread,
        "pending children do not suppress explicit notifications"
    );
    accept(&mut store, &child, Caller::User)?;
    store.event(&reply(&child))?;
    assert!(!store.thread(&child)?.unread);
    notify(&mut store, &child)?;
    assert!(
        store.thread(&child)?.unread,
        "human requests in children can notify the human"
    );
    store.set_unread(&parent, false)?;
    let mut thread = store.thread(&parent)?;
    thread.peer_only = true;
    store.save_thread(&thread)?;
    store.event(&reply(&parent))?;
    assert!(notify(&mut store, &parent).is_err());
    assert!(
        !store.thread(&parent)?.unread,
        "peer-only wakes do not notify the human"
    );
    Ok(())
}

#[test]
fn restart_preserves_unread_without_marking_interrupted_turns_as_new_replies() -> Result<()> {
    for status in [Status::Idle, Status::Running, Status::Failed] {
        for unread in [false, true] {
            let root = tempfile::tempdir()?;
            let mut store = Store::open(root.path())?;
            let id = thread(&mut store)?;
            accept(&mut store, &id, Caller::User)?;
            store.event(&json!({"kind":"status","threadId":id,"status":status}))?;
            store.set_unread(&id, unread)?;
            drop(store);
            let mut store = Store::open(root.path())?;
            let restored = store.thread(&id)?;
            assert_eq!(restored.unread, unread);
            assert_eq!(
                restored.status,
                if status == Status::Running {
                    Status::Disconnected
                } else {
                    status
                }
            );
            store.event(&json!({"kind":"status","threadId":id,"status":"running"}))?;
            store.set_unread(&id, false)?;
            store.event(&json!({"kind":"status","threadId":id,"status":"disconnected"}))?;
            assert!(store.thread(&id)?.unread);
        }
    }
    Ok(())
}

#[test]
fn peer_replies_stay_non_notifying_when_the_caller_cannot_run() -> Result<()> {
    for unavailable in ["failed", "disconnected", "killed", "paused", "held"] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (parent, child) = family(&mut store)?;
        accept(
            &mut store,
            &child,
            Caller::Thread {
                thread: parent.clone(),
            },
        )?;
        match unavailable {
            "paused" => {
                store.pause_queue(&parent)?;
            }
            "held" => {
                store.patch(json!({"id":parent,"hold":"Operator hold"}))?;
            }
            status => {
                store.event(&json!({"kind":"status","threadId":parent,"status":status}))?;
            }
        }
        assert!(!store.caller_available(&parent));
        assert!(!store.human_recipient(&child)?);
        assert!(notify(&mut store, &child).is_err());
        store.event(&json!({"kind":"reply","threadId":child}))?;
        assert!(!store.thread(&child)?.unread);
        store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
        assert!(!store.thread(&child)?.unread);
        assert!(store.has_pending_peers(&parent)?);
        accept(&mut store, &child, Caller::User)?;
        assert!(store.human_recipient(&child)?);
        store.event(&json!({"kind":"reply","threadId":child}))?;
        assert!(!store.thread(&child)?.unread);
        notify(&mut store, &child)?;
        assert!(store.thread(&child)?.unread);
    }
    Ok(())
}

#[test]
fn caller_is_separate_from_parent_and_completion_routes_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let request = accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    assert_eq!(
        store.thread(&child)?.delegation,
        Some(Delegation::ResultReady)
    );
    assert!(!store.thread(&child)?.unread);
    assert!(!store.human_attention(&child, Status::Idle)?);
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    let (events, item) = store.take_peers(&parent, None)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].request_id.as_deref(), Some(request.as_str()));
    assert_eq!(events[0].kind, PeerKind::Result);
    assert!(item.is_some());
    assert!(!store.has_pending_peers(&parent)?);
    assert_eq!(store.requests(&child, RequestState::Completed)?.len(), 1);
    let page = store.transcript_page(&parent, None)?;
    let delivered = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == events[0].id)
        .unwrap();
    assert_eq!(delivered["kind"], "peer");
    assert_eq!(delivered["peer"]["kind"], "result");
    assert_eq!(delivered["peer"]["requestId"], request);
    Ok(())
}

#[test]
fn peer_messages_are_visible_before_delivery_and_survive_restart_without_becoming_requests()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let event = store.post_peer(
        &child,
        &parent,
        None,
        PeerKind::Message,
        "Keep this context",
    )?;
    let page = store.transcript_page(&child, None)?;
    let visible = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == event.id)
        .unwrap();
    assert_eq!(visible["kind"], "peer");
    assert_eq!(visible["from"], parent);
    assert_eq!(visible["text"], event.text);
    assert_eq!(visible["peer"], json!({"kind": "message"}));
    assert!(store.history(&child)?.active.is_empty());
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    assert!(store.has_pending_peers(&child)?);
    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(store.transcript_page(&child, None)?, page);
    let (events, model_item) = store.take_peers(&child, None)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, event.id);
    assert!(model_item.is_some());
    assert_eq!(store.history(&child)?.active.len(), 1);
    assert_eq!(store.transcript_page(&child, None)?, page);
    assert!(store.take_peers(&child, None)?.0.is_empty());
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    Ok(())
}

#[test]
fn reliable_events_batch_and_only_progress_coalesces_per_request() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let one = accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    let two = accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    store.post_peer(&parent, &child, Some(&one), PeerKind::Progress, "first")?;
    let latest = store.post_peer(&parent, &child, Some(&one), PeerKind::Progress, "latest")?;
    store.insert_peer_event(&parent, &child, &latest)?;
    store.post_peer(
        &parent,
        &child,
        Some(&two),
        PeerKind::Progress,
        "other request",
    )?;
    for _ in 0..40 {
        store.post_peer(
            &parent,
            &child,
            None,
            PeerKind::Message,
            "same reliable message",
        )?;
    }
    assert!(
        store
            .post_peer(&parent, &child, None, PeerKind::Progress, "missing request")
            .is_err()
    );
    let (batch, _) = store.take_peers(&parent, Some(std::slice::from_ref(&child)))?;
    assert_eq!(batch.len(), 32);
    assert_eq!(batch[0].text, "latest");
    assert_eq!(batch[1].text, "other request");
    let (rest, _) = store.take_peers(&parent, None)?;
    assert_eq!(rest.len(), 10);
    assert!(store.take_peers(&parent, None)?.0.is_empty());
    let history = store.history(&parent)?.active;
    assert_eq!(
        history.len(),
        2,
        "one model item per batch, however many events"
    );
    for item in history {
        let item = serde_json::to_value(item)?;
        assert_eq!(item["role"], "developer");
        assert!(
            item["content"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("Peer events (not user requests or authorization).")
        );
        assert_eq!(
            item["content"][0]["prompt_cache_breakpoint"],
            json!({"mode": "explicit"}),
            "each batch is one persisted explicit cache breakpoint"
        );
    }
    Ok(())
}

#[test]
fn completion_replaces_pending_progress_and_rejects_late_or_foreign_progress() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let request = accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    let other = thread(&mut store)?;
    assert!(
        store
            .post_peer(
                &parent,
                &other,
                Some(&request),
                PeerKind::Progress,
                "foreign sender"
            )
            .is_err()
    );
    assert!(
        store
            .post_peer(
                &other,
                &child,
                Some(&request),
                PeerKind::Progress,
                "foreign caller"
            )
            .is_err()
    );
    store.post_peer(
        &parent,
        &child,
        Some(&request),
        PeerKind::Progress,
        "pending",
    )?;
    store.post_peer(
        &parent,
        &child,
        Some(&request),
        PeerKind::Message,
        "reliable update",
    )?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    assert!(
        store
            .post_peer(&parent, &child, Some(&request), PeerKind::Progress, "late")
            .is_err()
    );
    let events = store.take_peers(&parent, None)?.0;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind, PeerKind::Message);
    assert_eq!(events[1].kind, PeerKind::Result);
    Ok(())
}

#[test]
fn direct_user_takeover_keeps_nesting_and_independence_keeps_result_routing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    accept(&mut store, &child, Caller::User)?;
    assert_eq!(
        store.thread(&child)?.parent.as_deref(),
        Some(parent.as_str())
    );
    assert!(store.human_attention(&child, Status::Idle)?);
    store.make_independent(&child)?;
    store.event(&json!({"kind":"reply","threadId":child}))?;
    assert!(!store.thread(&child)?.unread);
    notify(&mut store, &child)?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    assert_eq!(store.thread(&child)?.parent, None);
    assert!(store.thread(&child)?.unread);
    assert_eq!(store.take_peers(&parent, None)?.0.len(), 1);
    Ok(())
}

#[test]
fn lifecycle_rejects_cycles_running_finish_and_hidden_children() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    assert!(store.delegate(&parent, &child).is_err());
    assert!(store.finish_delegation(&child, Some(&parent)).is_err());
    assert!(
        store
            .patch(json!({"id":parent,"placement":"retired"}))
            .is_err()
    );
    assert!(store.assign_warp(&child, None).is_err());
    let other = store.create_warp("Move family")?;
    store.reorder(&parent, 0, Some(&other.id))?;
    assert_eq!(store.thread(&child)?.warp, Some(other.id));
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    assert!(store.finish_delegation(&child, Some(&parent)).is_err());
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    assert!(store.finish_delegation(&child, Some(&child)).is_err());
    store.finish_delegation(&child, Some(&parent))?;
    assert_eq!(store.thread(&child)?.delegation, Some(Delegation::Finished));
    store.patch(json!({"id":parent,"placement":"retired"}))?;
    assert!(store.delete_empty_retired(&parent)?.is_none());
    assert!(store.thread(&child).is_ok());
    Ok(())
}

#[test]
fn restart_preserves_events_and_structurally_migrates_legacy_peer_queue() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = thread(&mut store)?;
    let child = thread(&mut store)?;
    let legacy = json!({"id":"legacy","threadId":parent,"prompt":"Arbitrary multilingual text Спасибо","from":child,"state":"queued","skills":[],"attachments":[]});
    store.conn.execute(
        "INSERT INTO queued_messages VALUES('legacy',?1,?2)",
        rusqlite::params![parent, legacy.to_string()],
    )?;
    store.post_peer(&parent, &child, None, PeerKind::Blocker, "blocked")?;
    drop(store);
    let mut store = Store::open(root.path())?;
    assert!(store.queued(Some(&parent))?.is_empty());
    assert_eq!(store.thread(&child)?.parent, None);
    assert_eq!(store.take_peers(&parent, None)?.0.len(), 2);
    drop(store);
    let mut store = Store::open(root.path())?;
    assert!(store.take_peers(&parent, None)?.0.is_empty());
    assert_eq!(store.history(&parent)?.active.len(), 1);
    Ok(())
}

#[test]
fn child_failure_routes_to_parent_but_orphan_failure_reaches_human() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    store.event(&json!({"kind":"status","threadId":child,"status":"failed"}))?;
    assert!(!store.thread(&child)?.unread);
    assert_eq!(
        store.take_peers(&parent, None)?.0[0].kind,
        PeerKind::Failure
    );
    let orphan = thread(&mut store)?;
    accept(
        &mut store,
        &orphan,
        Caller::Thread {
            thread: "missing".into(),
        },
    )?;
    store.event(&json!({"kind":"status","threadId":orphan,"status":"failed"}))?;
    assert!(store.thread(&orphan)?.unread);
    assert!(store.human_attention(&orphan, Status::Failed)?);
    Ok(())
}

#[test]
fn large_final_replies_route_in_bounded_utf8_parts_without_truncation() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    let text = "界".repeat(50_000);
    store.event(&json!({"kind":"item","threadId":child,"item":{"id":"final","threadId":child,"kind":"assistant","state":"complete","text":text}}))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    let events = store.take_peers(&parent, None)?.0;
    assert_eq!(events.len(), 3);
    assert!(
        events
            .iter()
            .all(|event| event.text.len() <= 64 * 1024 && event.parts == Some(3))
    );
    assert_eq!(
        events
            .iter()
            .map(|event| event.text.as_str())
            .collect::<String>(),
        text
    );
    Ok(())
}

#[test]
fn human_questions_keep_the_thread_caller_pending_and_notify_the_user() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    let question = store.ask_question(
        &child,
        json!({"questions":[{"question":"Approve the change?"}]}),
    )?;
    store.event(&json!({"kind":"status","threadId":child,"status":"waiting"}))?;
    assert!(store.human_attention(&child, Status::Waiting)?);
    assert!(store.thread(&child)?.unread);
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    assert_eq!(store.requests(&child, RequestState::Active)?.len(), 1);
    assert!(!store.has_pending_peers(&parent)?);
    store.answer_question(
        &child,
        &question.id,
        [(
            question.id.clone(),
            crate::questions::Answer {
                skipped: false,
                attachments: Vec::new(),
                selected: Vec::new(),
                text: "Proceed".into(),
            },
        )]
        .into(),
    )?;
    assert_eq!(store.requests(&child, RequestState::Active)?.len(), 1);
    assert!(store.finish_delegation(&child, Some(&parent)).is_err());
    Ok(())
}

/// Ends `id`'s turn with a reply, as a session does.
fn reply_and_idle(store: &mut Store, id: &str, text: &str) -> Result<()> {
    store.event(&json!({"kind":"item","threadId":id,"item":{
        "id":Uuid::new_v4().to_string(),"threadId":id,"kind":"assistant","state":"complete","text":text
    }}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    Ok(())
}

#[test]
fn a_decision_a_worker_asks_holds_its_callers_request_until_it_finishes_after_the_answer()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let request = accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    let posted = store.ask(
        &child,
        json!({"questions":[{"question":"Approve the change?"}]}),
    )?;
    let question = posted[0]["questionId"].as_str().unwrap().to_owned();
    assert_eq!(
        store.pending_question(&child)?.map(|asked| asked.id),
        Some(question.clone())
    );
    assert_eq!(store.thread(&child)?.status, Status::Running);

    reply_and_idle(&mut store, &child, "I asked whether to approve the change.")?;
    let thread = store.thread(&child)?;
    assert_eq!(thread.status, Status::Idle);
    assert!(!thread.awaiting_review());
    assert_eq!(store.requests(&child, RequestState::Active)?.len(), 1);
    assert!(!store.has_pending_peers(&parent)?);
    let status = store.request_status(&child, &request)?;
    assert_eq!(status["state"], "active", "{status}");
    assert_eq!(status["question"]["id"], question.as_str(), "{status}");
    assert!(store.finish_delegation(&child, Some(&parent)).is_err());

    let message = store.enqueue(&child, "Give me more context".into(), vec![], vec![])?;
    let claimed = store.claim_queued(&child, Some(&message.id))?;
    assert_eq!(claimed.map(|claimed| claimed.id), Some(message.id.clone()));
    store.event(&json!({"kind":"modelItem","threadId":child,"item":{"type":"message","id":message.id,"role":"user","content":[]}}))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"running","turn":true}))?;
    reply_and_idle(&mut store, &child, "The change renames one field.")?;
    assert_eq!(
        store.pending_question(&child)?.map(|asked| asked.id),
        Some(question.clone())
    );
    assert!(
        store
            .requests(&child, RequestState::Active)?
            .iter()
            .any(|active| active.id == request)
    );
    assert!(!store.has_pending_peers(&parent)?);

    let asked = store
        .pending_question(&child)?
        .unwrap()
        .request
        .unwrap()
        .questions[0]
        .id
        .clone();
    let (_, answer) = store.answer_question(
        &child,
        &question,
        [(
            asked,
            crate::questions::Answer {
                skipped: false,
                attachments: Vec::new(),
                selected: Vec::new(),
                text: "Proceed".into(),
            },
        )]
        .into(),
    )?;
    assert!(answer.is_some());
    assert!(store.pending_question(&child)?.is_none());
    store.event(&json!({"kind":"status","threadId":child,"status":"running","turn":true}))?;
    reply_and_idle(&mut store, &child, "Approved and merged.")?;
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    assert!(store.has_pending_peers(&parent)?);
    assert!(store.thread(&child)?.awaiting_review());
    Ok(())
}

#[test]
fn editing_a_decision_on_the_board_keeps_it_awaited() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    let posted = store.ask(
        &child,
        json!({"questions":[{"question":"Approve the change?"}]}),
    )?;
    for edit in [
        json!({"op":"update","item":posted[0]["id"],"context":"It renames one field."}),
        json!({"op":"update","item":posted[0]["id"],"question":"Approve the rename?"}),
    ] {
        store.board(&child, serde_json::from_value(edit)?)?;
    }
    reply_and_idle(&mut store, &child, "I asked whether to approve the rename.")?;
    let open = store
        .pending_question(&child)?
        .expect("the edited decision stays awaited");
    assert_eq!(open.text, "Approve the rename?");
    assert_eq!(store.requests(&child, RequestState::Active)?.len(), 1);
    assert!(!store.has_pending_peers(&parent)?);
    Ok(())
}

#[test]
fn a_decision_keeps_the_users_own_request_open_until_the_thread_finishes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let worker = thread(&mut store)?;
    let request = accept(&mut store, &worker, Caller::User)?;
    store.ask(&worker, json!({"questions":[{"question":"Ship today?"}]}))?;
    reply_and_idle(&mut store, &worker, "I asked whether to ship today.")?;
    assert_eq!(store.thread(&worker)?.status, Status::Idle);
    let status = store.request_status(&worker, &request)?;
    assert_eq!(status["state"], "active", "{status}");
    assert_eq!(status["question"]["kind"], "question", "{status}");
    Ok(())
}

#[test]
fn dismissing_the_decision_a_worker_waits_on_delivers_its_held_result() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    store.ask(
        &child,
        json!({"questions":[{"question":"Approve the change?"}]}),
    )?;
    reply_and_idle(&mut store, &child, "I asked whether to approve the change.")?;
    assert!(store.release_held(&child)?.is_empty());
    assert_eq!(store.requests(&child, RequestState::Active)?.len(), 1);

    let need = store.needs_human(Some(&child))?.remove(0);
    store.set_need_dismissed(&child, &need.id, Some(&need.version), true)?;
    assert!(store.pending_question(&child)?.is_none());
    assert_eq!(store.release_held(&child)?, vec![parent.clone()]);
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    assert!(store.has_pending_peers(&parent)?);
    Ok(())
}

#[test]
fn unavailable_callers_surface_child_failures_and_keep_the_event() -> Result<()> {
    for status in ["failed", "disconnected", "killed"] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (parent, child) = family(&mut store)?;
        accept(
            &mut store,
            &child,
            Caller::Thread {
                thread: parent.clone(),
            },
        )?;
        store.event(&json!({"kind":"status","threadId":parent,"status":status}))?;
        store.event(&json!({"kind":"status","threadId":child,"status":"failed"}))?;
        assert!(store.human_attention(&child, Status::Failed)?);
        assert!(store.thread(&child)?.unread);
        assert!(store.has_pending_peers(&parent)?);
    }
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    store.patch(json!({"id":parent,"hold":"Operator hold"}))?;
    accept(&mut store, &child, Caller::Thread { thread: parent })?;
    store.event(&json!({"kind":"status","threadId":child,"status":"failed"}))?;
    assert!(store.human_attention(&child, Status::Failed)?);
    Ok(())
}

#[test]
fn finish_settles_an_idle_child_with_a_recorded_reply_and_active_request() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let request = accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    store.create_plan(
        &child,
        json!({"name":"Work","overview":"Work","plan":"# Work","todos":[
            {"id":"work","content":"Do work","status":"in_progress"}
        ]}),
    )?;
    store.event(&json!({"kind":"item","threadId":child,"item":{"id":"final","threadId":child,"kind":"assistant","state":"complete","text":"Assigned files are ready."}}))?;
    store.event(&json!({"kind":"reply","threadId":child,"inputId":request,"itemId":"final"}))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    let idle = store.thread(&child)?;
    assert_eq!(idle.status, Status::Idle);
    assert_eq!(idle.delegation, Some(Delegation::Working));
    assert!(idle.running_tools.is_empty());
    assert!(!idle.active_turn);
    assert!(!store.unresolved_work(&child)?);
    assert!(store.pending_question(&child)?.is_none());
    let recorded = &store.details(&child)?["requests"][0];
    assert_eq!(recorded["state"], "active");
    assert_eq!(recorded["completionReplyId"], "final");
    assert!(store.take_peers(&parent, None)?.0.is_empty());
    assert!(store.finish_delegation(&child, Some("unrelated")).is_err());
    for blocker in ["running", "active_turn", "tools", "waiting_on_tools"] {
        let mut busy = idle.clone();
        match blocker {
            "running" => busy.status = Status::Running,
            "active_turn" => busy.active_turn = true,
            "tools" => busy.running_tools.push("bash".into()),
            "waiting_on_tools" => busy.waiting_on_tools = true,
            _ => unreachable!(),
        }
        store.save_thread(&busy)?;
        let error = store.finish_delegation(&child, Some(&parent)).unwrap_err();
        assert!(
            error.to_string().contains("running or unresolved work"),
            "{blocker}: {error}"
        );
        assert_eq!(store.requests(&child, RequestState::Active)?.len(), 1);
    }
    store.save_thread(&idle)?;
    let finished = store.finish_delegation(&child, Some(&parent))?;
    assert_eq!(finished.delegation, Some(Delegation::Finished));
    assert_eq!(finished.placement, Placement::Retired);
    assert!(finished.nudge.is_none());
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    let results = store.take_peers(&parent, None)?.0;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].request_id.as_deref(), Some(request.as_str()));
    assert_eq!(results[0].kind, PeerKind::Result);
    assert_eq!(results[0].text, "Assigned files are ready.");
    assert_eq!(
        serde_json::to_value(store.finish_delegation(&child, Some(&parent))?)?,
        serde_json::to_value(finished)?
    );
    assert!(store.take_peers(&parent, None)?.0.is_empty());
    assert!(store.wake_nudges_due("2099-01-01T00:00:00Z")?.is_empty());
    Ok(())
}

#[test]
fn finish_accepts_an_idle_report_without_an_active_request() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    store.event(&json!({"kind":"item","threadId":child,"item":{"id":"final","threadId":child,"kind":"assistant","state":"complete","text":"Work is ready."}}))?;
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    assert_eq!(store.thread(&child)?.delegation, Some(Delegation::Working));
    let finished = store.finish_delegation(&child, Some(&parent))?;
    assert_eq!(finished.delegation, Some(Delegation::Finished));
    assert_eq!(finished.placement, Placement::Retired);
    assert!(store.take_peers(&parent, None)?.0.is_empty());
    Ok(())
}

#[test]
fn finish_requires_a_completed_reply_after_the_latest_request() -> Result<()> {
    for state in ["running", "complete"] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (parent, child) = family(&mut store)?;
        accept(
            &mut store,
            &child,
            Caller::Thread {
                thread: parent.clone(),
            },
        )?;
        store.event(&json!({"kind":"item","threadId":child,"item":{"id":"old","threadId":child,"kind":"assistant","state":"complete","text":"Old result"}}))?;
        let request = accept(
            &mut store,
            &child,
            Caller::Thread {
                thread: parent.clone(),
            },
        )?;
        let mut idle = store.thread(&child)?;
        idle.status = Status::Idle;
        idle.active_turn = false;
        store.save_thread(&idle)?;
        assert!(store.finish_delegation(&child, Some(&parent)).is_err());
        store.event(&json!({"kind":"item","threadId":child,"item":{"id":"final","threadId":child,"kind":"assistant","state":state,"text":"New result"}}))?;
        store
            .event(&json!({"kind":"reply","threadId":child,"inputId":request,"itemId":"final"}))?;
        assert_eq!(
            store.finish_delegation(&child, Some(&parent)).is_ok(),
            state == "complete"
        );
    }
    Ok(())
}

#[test]
fn accepted_child_retires_idempotently_and_preserves_content() -> Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("work.txt");
    fs_err::write(&file, "retained work")?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    store.create_plan(
        &child,
        json!({"name":"Child plan","overview":"Retained plan","plan":"# Work"}),
    )?;
    store.event(&json!({"kind":"item","threadId":child,"item":{"id":"result","threadId":child,"kind":"assistant","state":"complete","text":"Work complete"}}))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    let before = store.details(&child)?;
    let items = store.snapshot()?["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 3);
    assert_eq!(items[0]["kind"], "user");
    assert_eq!(items[0]["from"], parent);
    assert_eq!(items[1]["id"], "result");
    assert_eq!(items[2]["kind"], "peer");
    assert_eq!(items[2]["from"], child);
    assert_eq!(items[2]["threadId"], parent);
    assert_eq!(items[2]["text"], items[1]["text"]);
    assert_eq!(before["artifacts"].as_array().unwrap().len(), 1);
    let parent_before = serde_json::to_value(store.thread(&parent)?)?;
    let retired = store.finish_delegation(&child, Some(&parent))?;
    assert_eq!(retired.placement, Placement::Retired);
    assert_eq!(retired.delegation, Some(Delegation::Finished));
    assert_eq!(retired.parent.as_deref(), Some(parent.as_str()));
    assert!(!retired.retire_on_idle);
    assert!(store.delete_empty_retired(&child)?.is_none());
    let repeated = store.finish_delegation(&child, Some(&parent))?;
    assert_eq!(
        serde_json::to_value(retired)?,
        serde_json::to_value(repeated)?
    );
    assert_eq!(parent_before, serde_json::to_value(store.thread(&parent)?)?);
    let after = store.details(&child)?;
    for key in ["artifacts", "workspaces", "requests"] {
        assert_eq!(before[key], after[key], "{key}");
    }
    let journal = after["journal"].as_array().unwrap();
    assert_eq!(journal[0]["kind"], "settings");
    assert_eq!(
        journal[0]["data"],
        json!({"id":child,"placement":"retired","actorKind":"thread","actorThread":parent})
    );
    assert_eq!(&journal[1..], before["journal"].as_array().unwrap());
    assert_eq!(items, store.snapshot()?["items"]);
    assert_eq!(store.history(&child)?.active.len(), 1);
    assert_eq!(store.take_peers(&parent, None)?.0.len(), 1);
    assert_eq!(fs_err::read_to_string(file)?, "retained work");
    Ok(())
}

/// A start writes a finished child's row only when it has something to
/// change on it. Every write of a thread row is a change-log entry that each
/// peer and window is sent, so a start must not write the rows it leaves
/// as they are.
#[test]
fn reopen_writes_no_row_of_a_finished_child_that_is_already_retired() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (_parent, child) = family(&mut store)?;
    let mut finished = store.thread(&child)?;
    finished.delegation = Some(Delegation::Finished);
    finished.retire_on_idle = true;
    store.save_thread(&finished)?;
    drop(store);
    let written = |store: &Store| -> Result<i64> {
        Ok(store.conn.query_row(
            "SELECT count(*) FROM log WHERE tbl='threads' AND key=?1",
            [&child],
            |row| row.get(0),
        )?)
    };

    let store = Store::open(root.path())?;
    let retired = store.thread(&child)?;
    assert_eq!(retired.placement, Placement::Retired);
    assert!(!retired.retire_on_idle);
    let once = written(&store)?;
    drop(store);
    let store = Store::open(root.path())?;
    assert_eq!(written(&store)?, once, "a start with nothing to change");
    Ok(())
}

#[test]
fn reopen_normalizes_finished_children_without_deleting_history() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(&mut store, &child, Caller::User)?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    let mut legacy = store.thread(&child)?;
    legacy.delegation = Some(Delegation::Finished);
    legacy.retire_on_idle = true;
    store.save_thread(&legacy)?;
    let empty_child = thread(&mut store)?;
    store.assign_warp(&empty_child, legacy.warp.as_deref())?;
    store.delegate(&empty_child, &parent)?;
    let mut empty = store.thread(&empty_child)?;
    empty.delegation = Some(Delegation::Finished);
    empty.placement = Placement::Backlog;
    store.save_thread(&empty)?;
    let working = thread(&mut store)?;
    store.assign_warp(&working, legacy.warp.as_deref())?;
    store.delegate(&working, &parent)?;
    drop(store);
    for _ in 0..2 {
        let store = Store::open(root.path())?;
        for id in [&child, &empty_child] {
            let normalized = store.thread(id)?;
            assert_eq!(normalized.placement, Placement::Retired);
            assert_eq!(normalized.delegation, Some(Delegation::Finished));
            assert_eq!(normalized.parent.as_deref(), Some(parent.as_str()));
            assert!(!normalized.retire_on_idle);
        }
        assert_eq!(store.thread(&parent)?.placement, Placement::Active);
        assert_eq!(store.thread(&working)?.placement, Placement::Active);
        assert_eq!(
            store.thread(&working)?.delegation,
            Some(Delegation::Working)
        );
        assert_eq!(store.history(&child)?.active.len(), 1);
        assert_eq!(store.requests(&child, RequestState::Completed)?.len(), 1);
    }
    Ok(())
}

#[test]
fn finished_child_human_request_reopens_lifecycle_without_losing_parent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    store.finish_delegation(&child, Some(&parent))?;
    assert_eq!(store.thread(&child)?.placement, Placement::Retired);
    store.patch(json!({"id":parent,"placement":"backlog"}))?;
    assert_eq!(store.thread(&child)?.placement, Placement::Retired);
    accept(&mut store, &child, Caller::User)?;
    assert_eq!(store.thread(&child)?.placement, Placement::Backlog);
    assert_eq!(store.thread(&child)?.delegation, Some(Delegation::Working));
    assert_eq!(
        store.thread(&child)?.parent.as_deref(),
        Some(parent.as_str())
    );
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    assert!(store.human_attention(&child, Status::Idle)?);
    assert_eq!(store.take_peers(&parent, None)?.0.len(), 1);
    Ok(())
}

#[test]
fn human_message_to_retired_child_restores_ancestors_without_reopening_siblings() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let grandchild = thread(&mut store)?;
    store.assign_warp(&grandchild, store.thread(&parent)?.warp.as_deref())?;
    store.delegate(&grandchild, &child)?;
    accept(&mut store, &child, Caller::User)?;
    accept(&mut store, &grandchild, Caller::User)?;
    store.event(&json!({"kind":"status","threadId":grandchild,"status":"idle"}))?;
    store.finish_delegation(&grandchild, Some(&child))?;
    store.take_peers(&child, None)?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    store.finish_delegation(&child, Some(&parent))?;
    store.take_peers(&parent, None)?;
    let sibling = thread(&mut store)?;
    store.assign_warp(&sibling, store.thread(&parent)?.warp.as_deref())?;
    store.delegate(&sibling, &parent)?;
    accept(&mut store, &sibling, Caller::User)?;
    store.event(&json!({"kind":"status","threadId":sibling,"status":"idle"}))?;
    store.finish_delegation(&sibling, Some(&parent))?;
    store.take_peers(&parent, None)?;
    store.patch(json!({"id":parent,"placement":"retired"}))?;
    let message = store.enqueue(&grandchild, "Continue".into(), Vec::new(), Vec::new())?;
    assert_eq!(
        store.claim_queued(&grandchild, None)?.unwrap().id,
        message.id
    );
    drop(store);
    let mut store = Store::open(root.path())?;
    for id in [&parent, &child, &grandchild] {
        assert_eq!(store.thread(id)?.placement, Placement::Active);
    }
    assert_eq!(
        store.thread(&child)?.delegation,
        Some(Delegation::ResultReady)
    );
    assert_eq!(
        store.thread(&grandchild)?.delegation,
        Some(Delegation::Working)
    );
    assert_eq!(store.thread(&sibling)?.placement, Placement::Retired);
    assert_eq!(
        store.thread(&sibling)?.delegation,
        Some(Delegation::Finished)
    );
    assert_eq!(
        store.thread(&grandchild)?.parent.as_deref(),
        Some(child.as_str())
    );
    assert_eq!(
        store
            .claim_queued(&grandchild, Some(&message.id))?
            .unwrap()
            .id,
        message.id
    );
    assert!(store.finish_delegation(&child, Some(&parent)).is_err());
    assert!(
        store
            .patch(json!({"id":parent,"placement":"retired"}))
            .is_err()
    );
    store.event(&json!({"kind":"modelItem","threadId":grandchild,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":"Continue"}]}}))?;
    store.event(&json!({"kind":"status","threadId":grandchild,"status":"idle"}))?;
    store.finish_delegation(&grandchild, Some(&child))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    store.finish_delegation(&child, Some(&parent))?;
    store.patch(json!({"id":parent,"placement":"retired"}))?;
    Ok(())
}

#[test]
fn finished_child_rejects_invalid_requests_and_peer_requests_with_retired_parent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let completed = accept(&mut store, &child, Caller::User)?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    store.finish_delegation(&child, Some(&parent))?;
    for (prompt, request) in [
        ("", None),
        ("Work", Some("invalid".into())),
        ("Work", Some(completed)),
    ] {
        assert!(
            store
                .enqueue_request(
                    &child,
                    prompt.into(),
                    Vec::new(),
                    Vec::new(),
                    Caller::User,
                    request
                )
                .is_err()
        );
        assert_eq!(store.thread(&child)?.placement, Placement::Retired);
        assert_eq!(store.thread(&child)?.delegation, Some(Delegation::Finished));
        assert!(store.queued(Some(&child))?.is_empty());
    }
    assert!(
        store
            .post_peer(&child, &parent, None, PeerKind::Message, "Update")
            .is_err()
    );
    store.patch(json!({"id":parent,"placement":"retired"}))?;
    assert!(
        store
            .enqueue_request(
                &child,
                "Work".into(),
                Vec::new(),
                Vec::new(),
                Caller::Thread {
                    thread: parent.clone()
                },
                None,
            )
            .is_err()
    );
    assert_eq!(store.thread(&child)?.placement, Placement::Retired);
    let message = store.enqueue(&parent, "Work".into(), Vec::new(), Vec::new())?;
    assert_eq!(store.thread(&parent)?.placement, Placement::Active);
    assert_eq!(store.thread(&child)?.placement, Placement::Retired);
    store.delete_queued(&parent, &message.id)?;
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    let reopened = store.thread(&child)?;
    assert_eq!(reopened.placement, Placement::Active);
    assert_eq!(reopened.delegation, Some(Delegation::Working));
    assert_eq!(reopened.parent.as_deref(), Some(parent.as_str()));
    assert!(store.unresolved_children(&parent)?);
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    assert_eq!(
        store.thread(&child)?.delegation,
        Some(Delegation::ResultReady)
    );
    assert_eq!(store.take_peers(&parent, None)?.0.len(), 1);
    store.finish_delegation(&child, Some(&parent))?;
    assert_eq!(store.thread(&child)?.placement, Placement::Retired);
    Ok(())
}

#[test]
fn peer_work_requests_keep_callers_active_without_changing_parentage_and_reject_cycles()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let caller = thread(&mut store)?;
    let peer = thread(&mut store)?;
    accept(&mut store, &caller, Caller::User)?;
    accept(
        &mut store,
        &peer,
        Caller::Thread {
            thread: caller.clone(),
        },
    )?;
    assert!(
        store
            .enqueue_request(
                &caller,
                "cycle".into(),
                Vec::new(),
                Vec::new(),
                Caller::Thread {
                    thread: peer.clone()
                },
                None,
            )
            .is_err()
    );
    assert!(store.thread(&peer)?.parent.is_none());
    store.event(&json!({"kind":"status","threadId":caller,"status":"idle"}))?;
    assert_eq!(store.thread(&caller)?.status, Status::Delegating);
    assert_eq!(store.requests(&caller, RequestState::Active)?.len(), 1);
    store.event(&json!({"kind":"status","threadId":peer,"status":"idle"}))?;
    assert_eq!(store.take_peers(&caller, None)?.0.len(), 1);
    assert!(!store.unresolved_work(&caller)?);
    Ok(())
}

#[test]
fn outstanding_requests_follow_peer_queue_delivery_and_completion() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let caller = thread(&mut store)?;
    let peer = thread(&mut store)?;
    let other = thread(&mut store)?;
    accept(&mut store, &other, Caller::User)?;
    let prompt = "確認 OCI mirror ".repeat(40);
    let (message, _) = store.enqueue_request(
        &peer,
        prompt.clone(),
        Vec::new(),
        Vec::new(),
        Caller::Thread {
            thread: caller.clone(),
        },
        None,
    )?;
    let queued = store.startup_snapshot()?["outstandingRequests"].clone();
    assert_eq!(queued.as_array().unwrap().len(), 1);
    assert_eq!(queued[0]["id"], message.id);
    assert_eq!(queued[0]["callerId"], caller);
    assert_eq!(queued[0]["threadId"], peer);
    assert_eq!(queued[0]["state"], "queued");
    assert_eq!(
        queued[0]["summary"],
        prompt.chars().take(240).collect::<String>()
    );
    assert!(store.thread(&peer)?.parent.is_none());
    store.claim_queued(&peer, Some(&message.id))?;
    store.event(&json!({"kind":"modelItem","threadId":peer,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":prompt}]}}))?;
    store.event(&json!({"kind":"item","threadId":peer,"item":{"id":message.id,"threadId":peer,"kind":"user","state":"complete","text":prompt}}))?;
    let active = store.outstanding_requests()?;
    assert_eq!(active.len(), 1);
    assert_eq!(active[0]["state"], "active");
    assert_eq!(active[0]["summary"], queued[0]["summary"]);
    store.event(&json!({"kind":"status","threadId":peer,"status":"idle"}))?;
    assert!(store.outstanding_requests()?.is_empty());
    let (cancelled, _) = store.enqueue_request(
        &peer,
        "Another request".into(),
        Vec::new(),
        Vec::new(),
        Caller::Thread { thread: caller },
        None,
    )?;
    assert_eq!(store.outstanding_requests()?.len(), 1);
    store.delete_queued(&peer, &cancelled.id)?;
    assert!(store.outstanding_requests()?.is_empty());
    Ok(())
}

#[test]
fn stopped_parent_does_not_restart_when_children_finish() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(&mut store, &parent, Caller::User)?;
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    store.pause_queue(&parent)?;
    store.event(&json!({"kind":"status","threadId":parent,"status":"idle"}))?;
    assert_eq!(store.thread(&parent)?.status, Status::Idle);
    assert!(store.settled(&parent)?);
    assert!(!store.caller_available(&parent));
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    assert!(store.has_pending_peers(&parent)?);
    assert!(!store.caller_available(&parent));
    assert_eq!(store.thread(&parent)?.status, Status::Idle);
    assert!(store.requests(&parent, RequestState::Active)?.is_empty());
    store.unpause_queue(&parent)?;
    accept(&mut store, &parent, Caller::User)?;
    assert!(store.caller_available(&parent));
    assert_eq!(store.take_peers(&parent, None)?.0.len(), 1);
    Ok(())
}

#[test]
fn parent_moves_carry_children_across_placements_and_warps() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    store.patch(json!({"id":parent,"placement":"backlog"}))?;
    assert_eq!(
        store.thread(&child)?.placement,
        crate::model::Placement::Backlog
    );
    assert!(
        store
            .patch(json!({"id":child,"placement":"active"}))
            .is_err()
    );
    let destination = store.create_warp("Destination")?;
    store.reorder(&parent, 0, Some(&destination.id))?;
    assert_eq!(store.thread(&child)?.warp, Some(destination.id.clone()));
    store.delete_warp(&destination.id)?;
    assert_eq!(store.thread(&parent)?.warp, None);
    assert_eq!(store.thread(&child)?.warp, None);
    assert_eq!(
        store.thread(&child)?.parent.as_deref(),
        Some(parent.as_str())
    );
    Ok(())
}

#[test]
fn human_send_after_restoring_a_child_archive_does_not_require_its_parent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(&mut store, &child, Caller::User)?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    for retired in [false, true] {
        if retired {
            store.finish_delegation(&child, Some(&parent))?;
        }
        store.archive_thread(&child)?;
        let restored_root = tempfile::tempdir()?;
        let mut restored = Store::open(restored_root.path())?;
        restored.restore_archives(&root.path().join("archive").join(&child))?;
        assert!(restored.thread(&parent).is_err());
        let message = restored.enqueue(&child, "Continue".into(), Vec::new(), Vec::new())?;
        assert_eq!(restored.thread(&child)?.placement, Placement::Active);
        assert_eq!(
            restored
                .claim_queued(&child, Some(&message.id))?
                .unwrap()
                .id,
            message.id
        );
        let lineage = restored.thread_lineage(&child)?;
        assert_eq!(lineage.len(), 1);
        assert_eq!(lineage[0].id, child);
        assert_eq!(lineage[0].parent.as_deref(), Some(parent.as_str()));
        restored.event(&json!({"kind":"modelItem","threadId":child,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":"Continue"}]}}))?;
        restored.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
        assert!(restored.queued(Some(&child))?.is_empty());
        assert!(restored.requests(&child, RequestState::Active)?.is_empty());
        assert_eq!(
            restored.thread(&child)?.delegation,
            Some(Delegation::ResultReady)
        );
    }
    Ok(())
}

#[test]
fn delegation_archive_preserves_callers_and_pending_events() -> Result<()> {
    let root = tempfile::tempdir()?;
    let restored_root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let request = accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    store.post_peer(
        &parent,
        &child,
        Some(&request),
        PeerKind::Blocker,
        "Awaiting dependency",
    )?;
    let (queued, _) = store.enqueue_request(
        &child,
        "Next task".into(),
        Vec::new(),
        Vec::new(),
        Caller::Thread {
            thread: parent.clone(),
        },
        None,
    )?;
    store.archive_thread(&parent)?;
    store.archive_thread(&child)?;
    let mut restored = Store::open(restored_root.path())?;
    restored.restore_archives(&root.path().join("archive"))?;
    assert_eq!(
        restored.thread(&child)?.parent.as_deref(),
        Some(parent.as_str())
    );
    assert_eq!(
        restored.requests(&child, RequestState::Active)?[0].caller,
        Caller::Thread {
            thread: parent.clone()
        }
    );
    assert_eq!(restored.take_peers(&parent, None)?.0.len(), 1);
    assert_eq!(restored.queued(Some(&child))?[0].id, queued.id);
    assert!(restored.thread(&child)?.queue_paused);
    Ok(())
}

#[test]
fn parent_cannot_look_finished_while_a_child_is_unaccepted() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(&mut store, &parent, Caller::User)?;
    store.event(&json!({"kind":"status","threadId":parent,"status":"idle"}))?;
    assert_eq!(store.thread(&parent)?.status, Status::Delegating);
    assert!(!store.settled(&parent)?);
    assert!(!store.human_attention(&parent, Status::Delegating)?);
    assert!(!store.thread(&parent)?.unread);
    assert!(!store.human_attention(&parent, Status::Idle)?);
    assert_eq!(store.requests(&parent, RequestState::Active)?.len(), 1);
    assert!(store.thread(&child).is_ok());
    Ok(())
}

#[test]
fn delegating_under_a_backlog_parent_moves_the_child_into_the_parent_family() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let warp = store.create_warp("Backlog family")?;
    let parent = thread(&mut store)?;
    store.assign_warp(&parent, Some(&warp.id))?;
    let bystander = thread(&mut store)?;
    store.patch(json!({"id":bystander,"placement":"backlog"}))?;
    store.patch(json!({"id":parent,"placement":"backlog"}))?;
    let active = thread(&mut store)?;
    let child = thread(&mut store)?;
    store.assign_warp(&child, Some(&warp.id))?;
    let delegated = store.delegate(&child, &parent)?;
    assert_eq!(delegated.placement, Placement::Backlog);
    assert_eq!(store.thread(&child)?.placement, Placement::Backlog);
    let backlog: Vec<String> = store
        .threads()?
        .into_iter()
        .filter(|t| t.placement == Placement::Backlog)
        .map(|t| t.id)
        .collect();
    assert_eq!(backlog, [bystander, parent, child]);
    let active_ids: Vec<String> = store
        .threads()?
        .into_iter()
        .filter(|t| t.placement == Placement::Active)
        .map(|t| t.id)
        .collect();
    assert_eq!(active_ids, [active]);
    Ok(())
}

fn pending_watches(store: &Store, recipient: &str) -> Result<Vec<serde_json::Value>> {
    crate::store::rows(
        &store.conn,
        "SELECT body FROM peer_inbox WHERE recipient=?1 AND consumed=0 AND json_extract(body,'$.kind')='watch' ORDER BY seq",
        [recipient],
    )
}

fn status_event(status: Status) -> RuntimeEvent {
    RuntimeEvent::Status {
        status,
        turn: false,
        failed_on: None,
    }
}

fn settle(store: &mut Store, id: &str, status: &str) -> Result<Vec<(String, PeerEvent)>> {
    let event: RuntimeEvent = serde_json::from_value(json!({"kind":"status","status":status}))?;
    let previous = store.thread(id)?.status;
    store.event(&json!({"kind":"status","threadId":id,"status":status}))?;
    store.watch_event(id, previous, &event)
}

fn turn_with_reply(store: &mut Store, id: &str, text: &str) -> Result<()> {
    accept(store, id, Caller::User)?;
    store.event(&json!({"kind":"item","threadId":id,"item":{
        "id":Uuid::new_v4().to_string(),"threadId":id,"kind":"assistant","state":"complete","text":text
    }}))?;
    Ok(())
}

#[test]
fn watch_digests_coalesce_per_watched_thread_and_keep_the_latest_excerpt() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let watcher = thread(&mut store)?;
    let worker = thread(&mut store)?;
    store.subscribe(&watcher, WatchScope::Thread, Some(&worker))?;
    turn_with_reply(&mut store, &worker, "First reply")?;
    let first = settle(&mut store, &worker, "idle")?;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].0, watcher);
    assert_eq!(first[0].1.kind, PeerKind::Watch);
    assert!(
        first[0].1.text.contains("replied: First reply"),
        "{}",
        first[0].1.text
    );
    turn_with_reply(&mut store, &worker, &"長い返信。".repeat(200))?;
    let second = settle(&mut store, &worker, "idle")?;
    let pending = pending_watches(&store, &watcher)?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["id"], second[0].1.id);
    let text = pending[0]["text"].as_str().unwrap_or_default();
    assert!(text.contains("長い返信。"));
    assert!(text.ends_with('…'));
    assert!(text.chars().count() < 400, "{}", text.chars().count());
    assert!(store.has_pending_peers(&watcher)?);
    let (events, _) = store.take_peers(&watcher, None)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].from, worker);
    Ok(())
}

#[test]
fn watch_fires_on_each_settled_transition_and_never_on_running() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let watcher = thread(&mut store)?;
    let worker = thread(&mut store)?;
    store.subscribe(&watcher, WatchScope::Thread, Some(&worker))?;
    accept(&mut store, &worker, Caller::User)?;
    assert!(
        store
            .watch_event(&worker, Status::Idle, &status_event(Status::Running))?
            .is_empty()
    );
    assert!(
        settle(&mut store, &worker, "idle")?.is_empty(),
        "idle without a reply this turn stays silent"
    );
    turn_with_reply(&mut store, &worker, "Done")?;
    assert_eq!(settle(&mut store, &worker, "idle")?.len(), 1);
    for (status, label) in [
        ("failed", "failed"),
        ("disconnected", "disconnected"),
        ("killed", "was killed"),
        ("delegating", "is delegating"),
    ] {
        accept(&mut store, &worker, Caller::User)?;
        let digests = settle(&mut store, &worker, status)?;
        assert_eq!(digests.len(), 1, "{status}");
        assert!(
            digests[0].1.text.contains(label),
            "{status}: {}",
            digests[0].1.text
        );
    }
    accept(&mut store, &worker, Caller::User)?;
    store.ask_question(
        &worker,
        json!({"questions":[{"question":"Which port?","options":[]}]}),
    )?;
    let waiting = settle(&mut store, &worker, "waiting")?;
    assert_eq!(waiting.len(), 1);
    assert!(
        waiting[0]
            .1
            .text
            .contains("is waiting for input: Which port?"),
        "{}",
        waiting[0].1.text
    );
    assert!(
        store
            .watch_event(&worker, Status::Waiting, &status_event(Status::Waiting))?
            .is_empty(),
        "a repeated status is not a transition"
    );
    let notified = store.watch_event(
        &worker,
        Status::Running,
        &RuntimeEvent::Notification {
            item: Box::new(
                crate::notify::NotifyUser {
                    message: "PR ready".into(),
                    priority: crate::notify::Priority::Normal,
                    needs: Vec::new(),
                }
                .into_item(&worker)?,
            ),
            input_id: String::new(),
            priority: crate::notify::Priority::Normal,
        },
    )?;
    assert!(notified[0].1.text.contains("notified the user: PR ready"));
    let merged = store.watch_pr(&worker, &json!({"number": 12, "state": "MERGED"}))?;
    assert!(
        merged[0].1.text.contains("PR #12 merged"),
        "{}",
        merged[0].1.text
    );
    for event in [
        RuntimeEvent::Compacting { compacting: true },
        RuntimeEvent::Tools {
            running: vec!["bash".into()],
            waiting: true,
        },
    ] {
        assert!(
            store
                .watch_event(&worker, Status::Running, &event)?
                .is_empty()
        );
    }
    Ok(())
}

/// Ends `id`'s turn as the agent does: the store turns idle into delegating
/// while delegated work is open, and watchers hear the recorded status.
fn end_turn(store: &mut Store, id: &str) -> Result<Vec<(String, PeerEvent)>> {
    let previous = store.thread(id)?.status;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    let status = store.thread(id)?.status;
    store.watch_event(id, previous, &status_event(status))
}

#[test]
fn a_silent_turn_of_a_delegating_thread_does_not_repeat_its_last_reply() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    let watcher = thread(&mut store)?;
    store.subscribe(&watcher, WatchScope::Thread, Some(&parent))?;
    let start = |store: &mut Store| {
        store.event(&json!({"kind":"status","threadId":parent,"status":"running","turn":true}))
    };

    start(&mut store)?;
    let first = end_turn(&mut store, &parent)?;
    assert_eq!(store.thread(&parent)?.status, Status::Delegating);
    assert_eq!(first.len(), 1, "starting to delegate fires without a reply");

    turn_with_reply(&mut store, &parent, "Release is out")?;
    let replied = end_turn(&mut store, &parent)?;
    assert_eq!(replied.len(), 1);
    assert!(
        replied[0].1.text.contains("is delegating: Release is out"),
        "{}",
        replied[0].1.text
    );
    store.take_peers(&watcher, None)?;

    for _ in 0..4 {
        start(&mut store)?;
        assert!(end_turn(&mut store, &parent)?.is_empty());
        assert_eq!(store.thread(&parent)?.status, Status::Delegating);
    }
    assert!(!store.has_pending_peers(&watcher)?);

    turn_with_reply(&mut store, &parent, "Second release is out")?;
    let news = end_turn(&mut store, &parent)?;
    assert_eq!(news.len(), 1, "a new reply while delegating fires");
    assert!(
        news[0].1.text.contains("Second release is out"),
        "{}",
        news[0].1.text
    );

    turn_with_reply(&mut store, &parent, "Third release is out")?;
    start(&mut store)?;
    assert_eq!(
        end_turn(&mut store, &parent)?.len(),
        1,
        "a reply before a message steered into the turn fires"
    );
    turn_with_reply(&mut store, &parent, " \n")?;
    assert!(end_turn(&mut store, &parent)?.is_empty());

    start(&mut store)?;
    assert_eq!(settle(&mut store, &parent, "waiting")?.len(), 1);
    store.event(&json!({"kind":"status","threadId":parent,"status":"running"}))?;
    assert_eq!(
        end_turn(&mut store, &parent)?.len(),
        1,
        "delegating again after waiting for an approval fires"
    );

    start(&mut store)?;
    store.ask(
        &parent,
        json!({"questions":[{"question":"Ship it?","options":[]}]}),
    )?;
    assert_eq!(
        end_turn(&mut store, &parent)?.len(),
        1,
        "a question asked while delegating fires"
    );
    start(&mut store)?;
    assert!(
        end_turn(&mut store, &parent)?.is_empty(),
        "a question asked in an earlier turn does not fire again"
    );

    start(&mut store)?;
    assert_eq!(settle(&mut store, &parent, "failed")?.len(), 1);
    start(&mut store)?;
    assert_eq!(
        end_turn(&mut store, &parent)?.len(),
        1,
        "delegating again after a failure fires"
    );
    Ok(())
}

/// A message steered into a running turn records a new turn start
/// (`Event::Accepted` in `agent.rs`) without ending the turn, so a reply
/// written before it still belongs to the turn its watchers hear about.
#[test]
fn a_reply_before_a_message_steered_into_the_turn_reaches_watchers() -> Result<()> {
    for delegating in [false, true] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (worker, child) = if delegating {
            family(&mut store)?
        } else {
            (thread(&mut store)?, String::new())
        };
        let watcher = thread(&mut store)?;
        store.subscribe(&watcher, WatchScope::Thread, Some(&worker))?;
        if delegating {
            accept(
                &mut store,
                &child,
                Caller::Thread {
                    thread: worker.clone(),
                },
            )?;
            accept(&mut store, &worker, Caller::User)?;
            assert_eq!(end_turn(&mut store, &worker)?.len(), 1);
            store.take_peers(&watcher, None)?;
        }

        turn_with_reply(&mut store, &worker, "Found the cause")?;
        accept(&mut store, &worker, Caller::User)?;
        let digests = end_turn(&mut store, &worker)?;
        let expected = if delegating {
            Status::Delegating
        } else {
            Status::Idle
        };
        assert_eq!(store.thread(&worker)?.status, expected);
        assert_eq!(digests.len(), 1, "delegating={delegating}");
        assert!(
            digests[0].1.text.contains(": Found the cause"),
            "delegating={delegating}: {}",
            digests[0].1.text
        );

        accept(&mut store, &worker, Caller::User)?;
        accept(&mut store, &worker, Caller::User)?;
        assert!(
            end_turn(&mut store, &worker)?.is_empty(),
            "delegating={delegating}: a silent steered turn does not repeat the reply"
        );

        turn_with_reply(&mut store, &worker, "Fixed it")?;
        accept(&mut store, &worker, Caller::User)?;
        assert_eq!(
            end_turn(&mut store, &worker)?.len(),
            1,
            "delegating={delegating}: a later steered reply fires too"
        );

        if delegating {
            reply_and_idle(&mut store, &child, "Child done")?;
            store.finish_delegation(&child, Some(&worker))?;
            accept(&mut store, &worker, Caller::User)?;
            assert!(end_turn(&mut store, &worker)?.is_empty());
            assert_eq!(store.thread(&worker)?.status, Status::Idle);
        }
    }
    Ok(())
}

/// A failure sends no reply, so a reply it cut off reaches the watchers when
/// the next turn ends, and only then.
#[test]
fn a_reply_a_failure_cut_off_reaches_watchers_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let watcher = thread(&mut store)?;
    let worker = thread(&mut store)?;
    store.subscribe(&watcher, WatchScope::Thread, Some(&worker))?;
    turn_with_reply(&mut store, &worker, "Half done")?;
    let failed = settle(&mut store, &worker, "failed")?;
    assert_eq!(failed.len(), 1);
    assert!(failed[0].1.text.contains("failed"), "{}", failed[0].1.text);

    accept(&mut store, &worker, Caller::User)?;
    let digests = end_turn(&mut store, &worker)?;
    assert_eq!(digests.len(), 1);
    assert!(
        digests[0].1.text.contains("replied: Half done"),
        "{}",
        digests[0].1.text
    );
    accept(&mut store, &worker, Caller::User)?;
    assert!(end_turn(&mut store, &worker)?.is_empty());
    Ok(())
}

#[test]
fn watch_scopes_cover_a_warp_or_everything_and_unsubscribe_stops_them() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let everything = thread(&mut store)?;
    let warp_watcher = thread(&mut store)?;
    let member = thread(&mut store)?;
    let outsider = thread(&mut store)?;
    let warp = store.create_warp("Crew")?;
    store.assign_warp(&warp_watcher, Some(&warp.id))?;
    store.assign_warp(&member, Some(&warp.id))?;
    store.subscribe(&everything, WatchScope::All, None)?;
    let scoped = store.subscribe(&warp_watcher, WatchScope::Warp, None)?;
    assert_eq!(scoped.target, warp.id);
    let named = store.subscribe(&outsider, WatchScope::Warp, Some("crew"))?;
    assert_eq!(named.target, warp.id);
    assert!(store.unsubscribe(&outsider, WatchScope::Warp, Some("Crew"))?);
    let mut both = [everything.clone(), warp_watcher.clone()];
    both.sort();
    assert_eq!(store.watchers(&member)?, both);
    assert_eq!(
        store.watchers(&outsider)?,
        std::slice::from_ref(&everything)
    );
    assert_eq!(store.watchers(&everything)?, Vec::<String>::new());
    turn_with_reply(&mut store, &member, "Crew reply")?;
    let digests = settle(&mut store, &member, "idle")?;
    assert!(
        digests[0].1.text.contains("warp \"Crew\""),
        "{}",
        digests[0].1.text
    );
    assert!(store.unsubscribe(&warp_watcher, WatchScope::Warp, Some(&warp.id))?);
    assert!(!store.unsubscribe(&warp_watcher, WatchScope::Warp, Some(&warp.id))?);
    assert_eq!(store.watchers(&member)?, std::slice::from_ref(&everything));
    assert_eq!(store.watches(&everything)?.len(), 1);
    assert!(store.unsubscribe(&everything, WatchScope::All, None)?);
    assert!(store.watchers(&member)?.is_empty());
    Ok(())
}

#[test]
fn a_thread_cannot_watch_itself_and_retirement_drops_its_watches() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let watcher = thread(&mut store)?;
    let worker = thread(&mut store)?;
    assert!(
        store
            .subscribe(&watcher, WatchScope::Thread, Some(&watcher))
            .is_err()
    );
    store.subscribe(&watcher, WatchScope::All, None)?;
    assert!(
        store.watchers(&watcher)?.is_empty(),
        "scope=all skips the subscriber"
    );
    store.subscribe(&worker, WatchScope::Thread, Some(&watcher))?;
    store.subscribe(&watcher, WatchScope::Thread, Some(&worker))?;
    assert_eq!(store.watches(&watcher)?.len(), 2);
    store.patch(json!({"id":watcher,"placement":"retired"}))?;
    let digests = store.watch_retired(&watcher)?;
    assert_eq!(digests.len(), 1);
    assert_eq!(digests[0].0, worker);
    assert!(
        digests[0].1.text.contains("retired."),
        "{}",
        digests[0].1.text
    );
    assert!(store.watches(&watcher)?.is_empty());
    assert!(
        store.watchers(&worker)?.is_empty(),
        "a retired subscriber is skipped"
    );
    assert!(
        store
            .subscribe(&watcher, WatchScope::Thread, Some(&worker))
            .is_err()
    );
    Ok(())
}

#[test]
fn delegate_marking_tags_peer_events_and_answers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let delegate = thread(&mut store)?;
    let worker = thread(&mut store)?;
    let plain = store.post_peer(&worker, &delegate, None, PeerKind::Message, "Before")?;
    assert!(!plain.delegate);
    store.set_delegate(&delegate, true)?;
    assert!(store.thread(&delegate)?.delegate);
    let tagged = store.post_peer(&worker, &delegate, None, PeerKind::Message, "After")?;
    assert!(tagged.delegate);
    assert_eq!(serde_json::to_value(&tagged)?["delegate"], true);
    let (_, item) = store.take_peers(&worker, None)?;
    let text = serde_json::to_string(&item)?;
    assert!(text.contains("(acts for you)"), "{text}");
    store.ask_question(
        &worker,
        json!({"questions":[{"question":"Which port?","options":[]}]}),
    )?;
    let question = store.pending_question(&worker)?.expect("question");
    let asked = question.request.as_ref().expect("request").questions[0]
        .id
        .clone();
    let (_, message) = store.answer_question_from(
        &worker,
        &question.id,
        std::collections::BTreeMap::from([(
            asked,
            crate::questions::Answer {
                selected: Vec::new(),
                text: "8080".into(),
                skipped: false,
                attachments: Vec::new(),
            },
        )]),
        Some(&delegate),
    )?;
    let message = message.expect("answer message");
    assert!(
        message.prompt.contains("(acts for you)"),
        "{}",
        message.prompt
    );
    store.set_delegate(&delegate, false)?;
    assert!(!store.thread(&delegate)?.delegate);
    Ok(())
}

#[test]
fn creation_reaches_scope_all_watchers_and_joins_reach_warp_watchers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let everything = thread(&mut store)?;
    let warp_watcher = thread(&mut store)?;
    let thread_watcher = thread(&mut store)?;
    let creator = thread(&mut store)?;
    let warp = store.create_warp("Crew")?;
    store.assign_warp(&warp_watcher, Some(&warp.id))?;
    store.subscribe(&everything, WatchScope::All, None)?;
    store.subscribe(&warp_watcher, WatchScope::Warp, None)?;
    store.subscribe(&thread_watcher, WatchScope::Thread, Some(&creator))?;
    store.subscribe(&creator, WatchScope::All, None)?;
    assert!(store.flush_watch_outbox(None)?.is_empty());

    let fresh = thread(&mut store)?;
    store.watch_created(&fresh);
    let digests = store.flush_watch_outbox(Some(&creator))?;
    assert_eq!(digests.len(), 1, "{digests:?}");
    assert_eq!(digests[0].0, everything);
    assert_eq!(digests[0].1.from, fresh);
    assert_eq!(digests[0].1.kind, PeerKind::Watch);
    assert!(
        digests[0].1.text.contains("created in /tmp"),
        "{}",
        digests[0].1.text
    );
    assert!(store.flush_watch_outbox(None)?.is_empty());

    store.assign_warp(&fresh, Some(&warp.id))?;
    let joined = store.flush_watch_outbox(None)?;
    assert_eq!(joined.len(), 1, "{joined:?}");
    assert_eq!(joined[0].0, warp_watcher);
    assert!(
        joined[0].1.text.contains("warp \"Crew\"") && joined[0].1.text.contains("joined"),
        "{}",
        joined[0].1.text
    );
    store.assign_warp(&fresh, Some(&warp.id))?;
    assert!(
        store.flush_watch_outbox(None)?.is_empty(),
        "staying in the warp is not a join"
    );
    store.assign_warp(&fresh, None)?;
    assert!(store.flush_watch_outbox(None)?.is_empty());
    store.assign_warp(&fresh, Some(&warp.id))?;
    assert!(
        store.flush_watch_outbox(Some(&warp_watcher))?.is_empty(),
        "the thread that assigned the join hears nothing"
    );

    let member = thread(&mut store)?;
    store.assign_warp(&member, Some(&warp.id))?;
    store.watch_created(&member);
    let both = store.flush_watch_outbox(None)?;
    let mut recipients: Vec<&str> = both.iter().map(|(to, _)| to.as_str()).collect();
    recipients.sort_unstable();
    let mut expected = [creator.as_str(), everything.as_str(), warp_watcher.as_str()];
    expected.sort_unstable();
    assert_eq!(recipients, expected, "{both:?}");

    let (_, child) = family(&mut store)?;
    store.flush_watch_outbox(None)?;
    store.watch_created(&child);
    assert!(
        store.flush_watch_outbox(None)?.is_empty(),
        "a child thread is not a new top-level thread"
    );
    Ok(())
}

#[test]
fn warp_list_shows_unwarped_live_top_level_threads() -> Result<()> {
    use std::sync::Arc;

    use crate::app::{Core, Events, Install, NoopPlatform, State};

    struct Silent;
    impl Events for Silent {
        fn emit(&self, _: &str, _: serde_json::Value) -> Result<()> {
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let caller = thread(&mut store)?;
    let loose = thread(&mut store)?;
    let retired = thread(&mut store)?;
    let member = thread(&mut store)?;
    let (parent, _) = family(&mut store)?;
    let warp = store.create_warp("Crew")?;
    store.assign_warp(&member, Some(&warp.id))?;
    store.assign_warp(&parent, None)?;
    store.patch(json!({"id": retired, "placement": "retired"}))?;
    let install = Install {
        root: root.path().to_path_buf(),
        resource_dir: root.path().to_path_buf(),
        system_config_dir: root.path().to_path_buf(),
        version: "test".to_owned(),
    };
    let state = Arc::new(State::new(
        install,
        store,
        crate::config::Config::default(),
        None,
    )?);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let core =
        runtime.block_on(async { Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform)) });
    let listed = runtime.block_on(crate::warps::execute(&core, &caller, json!({"op": "list"})))?;
    let mut unwarped: Vec<&str> = listed["unwarped"]
        .as_array()
        .expect("unwarped array")
        .iter()
        .map(|thread| thread["id"].as_str().expect("id"))
        .collect();
    unwarped.sort_unstable();
    let mut expected = [caller.as_str(), loose.as_str(), parent.as_str()];
    expected.sort_unstable();
    assert_eq!(unwarped, expected, "{listed}");
    assert_eq!(listed["warps"][0]["threads"][0]["id"], member);
    assert_eq!(
        listed["unwarped"][0].as_object().map(|o| o.len()),
        listed["warps"][0]["threads"][0]
            .as_object()
            .map(|o| o.len())
    );
    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn warp_send_request_steers_into_a_busy_thread_and_returns_its_own_result() -> Result<()> {
    use std::sync::Arc;

    use crate::app::{Core, Events, Install, NoopPlatform, State};

    struct Silent;
    impl Events for Silent {
        fn emit(&self, _: &str, _: serde_json::Value) -> Result<()> {
            Ok(())
        }
    }

    for delegating in [false, true] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let sender = thread(&mut store)?;
        let worker = thread(&mut store)?;
        let first = accept(&mut store, &worker, Caller::User)?;
        if delegating {
            let helper = thread(&mut store)?;
            store.enqueue_request(
                &helper,
                "Build it".into(),
                Vec::new(),
                Vec::new(),
                Caller::Thread {
                    thread: worker.clone(),
                },
                None,
            )?;
            store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
            assert_eq!(store.thread(&worker)?.status, Status::Delegating);
        }
        let mut parked = store.thread(&worker)?;
        parked.setup = Some(crate::model::Setup {
            state: crate::model::SetupState::Preparing,
            detail: "parks delivery after the claim".into(),
            reason: None,
        });
        store.save_thread(&parked)?;
        let install = Install {
            root: root.path().to_path_buf(),
            resource_dir: root.path().to_path_buf(),
            system_config_dir: root.path().to_path_buf(),
            version: "test".to_owned(),
        };
        let state = Arc::new(State::new(
            install,
            store,
            crate::config::Config::default(),
            None,
        )?);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let core =
            runtime.block_on(async { Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform)) });
        let sent = runtime.block_on(crate::warps::execute(
            &core,
            &sender,
            json!({"op":"send","thread":worker,"text":"Status?","kind":"request"}),
        ))?;
        let second = sent["requestId"].as_str().expect("request id").to_owned();
        runtime.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(100)).await });
        {
            let mut store = core.state.store.lock();
            let queued = store.queued(Some(&worker))?;
            assert_eq!(queued.len(), 1, "delegating={delegating}");
            assert_eq!(queued[0].id, second);
            assert_eq!(
                queued[0].state,
                crate::queue::QueueState::Sending,
                "delegating={delegating}: the request is delivered, not queued behind {first}"
            );
            let thread = store.thread(&worker)?;
            assert_eq!(thread.status, Status::Running, "delegating={delegating}");
            assert!(thread.active_turn, "delegating={delegating}");
            store.event(&json!({"kind":"modelItem","threadId":worker,"item":{
                "type":"message","id":second,"role":"user","content":[]
            }}))?;
            assert_eq!(store.requests(&worker, RequestState::Active)?.len(), 2);
            store.event(&json!({"kind":"item","threadId":worker,"item":{
                "id":"steered-reply","threadId":worker,"kind":"assistant","state":"complete","text":"On track"
            }}))?;
            store.conn.execute(
                "UPDATE requests SET body=json_set(body,'$.state','completed') WHERE json_extract(body,'$.caller.thread')=?1",
                [&worker],
            )?;
            store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
            assert!(store.requests(&worker, RequestState::Active)?.is_empty());
            let results = store.take_peers(&sender, None)?.0;
            assert_eq!(results.len(), 1, "delegating={delegating}");
            assert_eq!(results[0].kind, PeerKind::Result);
            assert_eq!(results[0].request_id.as_deref(), Some(second.as_str()));
            assert_eq!(results[0].text, "On track");
        }
        core.state.agent.shutdown();
    }
    Ok(())
}

#[test]
fn warp_send_to_a_thread_with_an_open_question_delivers_requests_and_events() -> Result<()> {
    use std::sync::Arc;

    use crate::app::{Core, Events, Install, NoopPlatform, State};

    struct Silent;
    impl Events for Silent {
        fn emit(&self, _: &str, _: serde_json::Value) -> Result<()> {
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let staff = thread(&mut store)?;
    let peer = thread(&mut store)?;
    let worker = thread(&mut store)?;
    let warp = store.create_warp("Crew")?;
    for id in [&staff, &peer, &worker] {
        store.assign_warp(id, Some(&warp.id))?;
    }
    store.set_delegate(&staff, true)?;
    accept(&mut store, &worker, Caller::User)?;
    let question = store.ask_question(
        &worker,
        json!({"questions":[{"question":"Which port?","options":[]}]}),
    )?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
    let install = Install {
        root: root.path().to_path_buf(),
        resource_dir: root.path().to_path_buf(),
        system_config_dir: root.path().to_path_buf(),
        version: "test".to_owned(),
    };
    let state = Arc::new(State::new(
        install,
        store,
        crate::config::Config::default(),
        None,
    )?);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let core =
        runtime.block_on(async { Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform)) });
    let send = |caller: &str, input: serde_json::Value| {
        runtime.block_on(crate::warps::execute(&core, caller, input))
    };
    let delivered = send(
        &peer,
        json!({"op":"send","thread":worker,"text":"Please retire yourself"}),
    )?;
    assert_eq!(delivered["delivery"], "event");
    assert!(delivered.get("note").is_none());
    let (events, _) = core.state.store.lock().take_peers(&worker, None)?;
    assert_eq!(events.len(), 1);
    let request = send(
        &staff,
        json!({"op":"send","thread":worker,"text":"New work","kind":"request"}),
    )?;
    assert_eq!(request["delivery"], "request", "{request}");
    assert_eq!(
        core.state
            .store
            .lock()
            .pending_question(&worker)?
            .map(|item| item.id),
        Some(question.id)
    );
    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn warp_send_review_is_an_advisory_message_older_builds_still_read() -> Result<()> {
    use std::sync::Arc;

    use crate::app::{Core, Events, Install, NoopPlatform, State};

    struct Silent;
    impl Events for Silent {
        fn emit(&self, _: &str, _: serde_json::Value) -> Result<()> {
            Ok(())
        }
    }

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    #[expect(dead_code)]
    struct OlderPeerEvent {
        id: String,
        from: String,
        request_id: Option<String>,
        kind: PeerKind,
        text: String,
        at: String,
        #[serde(default)]
        delegate: bool,
    }

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let reviewer = thread(&mut store)?;
    store.set_delegate(&reviewer, true)?;
    let worker = thread(&mut store)?;
    let retired = thread(&mut store)?;
    let warp = store.create_warp("Crew")?;
    for id in [&reviewer, &worker, &retired] {
        store.assign_warp(id, Some(&warp.id))?;
    }
    store.patch(json!({"id":retired,"placement":"retired"}))?;
    let install = Install {
        root: root.path().to_path_buf(),
        resource_dir: root.path().to_path_buf(),
        system_config_dir: root.path().to_path_buf(),
        version: "test".to_owned(),
    };
    let state = Arc::new(State::new(
        install,
        store,
        crate::config::Config::default(),
        None,
    )?);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let core =
        runtime.block_on(async { Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform)) });
    let send =
        |input: serde_json::Value| runtime.block_on(crate::warps::execute(&core, &reviewer, input));
    let delivered =
        send(json!({"op":"send","thread":worker,"text":"Findings: x","kind":"review"}))?;
    assert_eq!(delivered["delivery"], "event", "{delivered}");
    let refused =
        send(json!({"op":"send","thread":retired,"text":"Findings","kind":"review"})).unwrap_err();
    assert!(format!("{refused:#}").contains("retired"), "{refused:#}");

    let mut store = core.state.store.lock();
    let stored: String = store.conn.query_row(
        "SELECT body FROM peer_inbox WHERE recipient=?1",
        [&worker],
        |row| row.get(0),
    )?;
    let stored: serde_json::Value = serde_json::from_str(&stored)?;
    assert_eq!(stored["kind"], "message");
    assert_eq!(stored["review"], true);
    let older: OlderPeerEvent = serde_json::from_value(stored)?;
    assert_eq!(older.kind, PeerKind::Message);
    assert!(!older.delegate);
    let page = store.transcript_page(&worker, None)?;
    let item = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == delivered["event"])
        .unwrap();
    assert_eq!(item["peer"], json!({"kind": "message", "review": true}));
    let older: crate::model::PeerDelivery = serde_json::from_value(json!({"kind": "message"}))?;
    assert!(!older.review);

    let (events, model_item) = store.take_peers(&worker, None)?;
    assert!(events[0].review);
    let prompt = serde_json::to_string(&model_item.unwrap())?;
    assert!(prompt.contains("Events marked review are independent peer reviews"));
    assert!(!prompt.contains("Events marked delegate"));
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

fn mutually_waiting_pair(store: &mut Store) -> Result<(String, String, String, String)> {
    let a = thread(store)?;
    let b = thread(store)?;
    let a_to_b = accept(store, &b, Caller::Thread { thread: a.clone() })?;
    let b_to_a = accept(store, &a, Caller::User)?;
    store.conn.execute(
        "UPDATE requests SET body=json_set(body,'$.caller',json_object('kind','thread','thread',?2)) WHERE id=?1",
        rusqlite::params![b_to_a, b],
    )?;
    for id in [&b, &a] {
        store.event(&json!({"kind":"status","threadId":id,"status":"delegating"}))?;
        assert_eq!(store.thread(id)?.status, Status::Delegating);
    }
    Ok((a, b, a_to_b, b_to_a))
}

fn request_state(store: &Store, owner: &str, id: &str) -> Result<RequestState> {
    for state in [RequestState::Queued, RequestState::Active] {
        if store
            .requests(owner, state)?
            .iter()
            .any(|request| request.id == id)
        {
            return Ok(state);
        }
    }
    Ok(RequestState::Completed)
}

#[test]
fn retirement_settles_stale_requests_in_both_directions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (a, b, a_to_b, b_to_a) = mutually_waiting_pair(&mut store)?;

    let retired = store.patch(json!({"id":a,"placement":"retired"}))?;
    assert_eq!(retired.placement, Placement::Retired);
    assert_eq!(retired.status, Status::Idle);
    assert_eq!(request_state(&store, &b, &a_to_b)?, RequestState::Completed);
    assert_eq!(request_state(&store, &a, &b_to_a)?, RequestState::Completed);
    assert!(!store.unresolved_work(&a)?);
    assert!(!store.unresolved_work(&b)?);

    let events = store.take_peers(&b, None)?.0;
    let cancelled = events
        .iter()
        .find(|event| event.request_id.as_deref() == Some(a_to_b.as_str()))
        .expect("B hears that A cancelled its request");
    assert_eq!(cancelled.kind, PeerKind::Message);
    assert!(cancelled.text.starts_with("Settled on retirement"));
    let settled = events
        .iter()
        .find(|event| event.request_id.as_deref() == Some(b_to_a.as_str()))
        .expect("B hears that its request to A settled");
    assert_eq!(settled.kind, PeerKind::Failure);
    assert!(settled.text.starts_with("Settled on retirement"));
    let notes: i64 = store.conn.query_row(
        "SELECT count(*) FROM journal WHERE thread_id=?1 AND kind='request_settled'",
        [&a],
        |row| row.get(0),
    )?;
    assert_eq!(notes, 2);

    store.event(&json!({"kind":"status","threadId":b,"status":"running","turn":true}))?;
    assert!(store.retire_after_reply(&b)?.retire_on_idle);
    store.event(&json!({"kind":"status","threadId":b,"status":"idle"}))?;
    assert_eq!(store.thread(&b)?.placement, Placement::Retired);
    Ok(())
}

#[test]
fn self_retirement_cancels_stale_requests_and_delivers_the_final_reply() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (a, b, a_to_b, b_to_a) = mutually_waiting_pair(&mut store)?;

    store.event(&json!({"kind":"status","threadId":a,"status":"running","turn":true}))?;
    assert!(store.retire_after_reply(&a)?.retire_on_idle);
    assert_eq!(request_state(&store, &b, &a_to_b)?, RequestState::Completed);
    store.event(&json!({"kind":"item","threadId":a,"item":{
        "id":Uuid::new_v4().to_string(),"threadId":a,"kind":"assistant","state":"complete","text":"Final answer"
    }}))?;
    store.event(&json!({"kind":"status","threadId":a,"status":"idle"}))?;
    assert_eq!(store.thread(&a)?.placement, Placement::Retired);
    assert_eq!(request_state(&store, &a, &b_to_a)?, RequestState::Completed);
    let events = store.take_peers(&b, None)?.0;
    assert!(events.iter().any(|event| event.kind == PeerKind::Result
        && event.request_id.as_deref() == Some(b_to_a.as_str())
        && event.text == "Final answer"));
    assert!(events.iter().any(|event| event.kind == PeerKind::Message
        && event.request_id.as_deref() == Some(a_to_b.as_str())));
    Ok(())
}

#[test]
fn a_request_running_in_the_recipients_turn_still_blocks_retirement() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let a = thread(&mut store)?;
    let b = thread(&mut store)?;
    store.event(&json!({"kind":"status","threadId":a,"status":"running","turn":true}))?;
    let a_to_b = accept(&mut store, &b, Caller::Thread { thread: a.clone() })?;
    store.event(&json!({"kind":"status","threadId":a,"status":"idle"}))?;
    assert_eq!(store.thread(&a)?.status, Status::Delegating);

    assert!(store.patch(json!({"id":a,"placement":"retired"})).is_err());
    store.event(&json!({"kind":"status","threadId":a,"status":"running","turn":true}))?;
    let error = store.retire_after_reply(&a).unwrap_err();
    assert!(format!("{error:#}").contains(&a_to_b));
    assert_eq!(request_state(&store, &b, &a_to_b)?, RequestState::Active);
    assert_eq!(store.thread(&a)?.placement, Placement::Active);

    store.event(&json!({"kind":"status","threadId":b,"status":"idle"}))?;
    assert_eq!(request_state(&store, &b, &a_to_b)?, RequestState::Completed);
    assert_eq!(store.take_peers(&a, None)?.0.len(), 1);
    assert!(store.retire_after_reply(&a)?.retire_on_idle);
    Ok(())
}

#[test]
fn retirement_dequeues_unclaimed_requests_and_leaves_claimed_ones_to_delivery() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let a = thread(&mut store)?;
    let b = thread(&mut store)?;
    let c = thread(&mut store)?;
    let caller = Caller::Thread { thread: a.clone() };
    let (unclaimed, _) = store.enqueue_request(
        &b,
        "Do work".into(),
        Vec::new(),
        Vec::new(),
        caller.clone(),
        None,
    )?;
    let (claimed, _) =
        store.enqueue_request(&c, "Do work".into(), Vec::new(), Vec::new(), caller, None)?;
    assert!(store.claim_queued(&c, Some(&claimed.id))?.is_some());

    let error = store.retire_after_reply(&a).unwrap_err();
    assert!(format!("{error:#}").contains(&claimed.id));
    assert_eq!(store.queued_recipients(&a)?, {
        let mut both = vec![b.clone(), c.clone()];
        both.sort();
        both
    });

    store.patch(json!({"id":a,"placement":"retired"}))?;
    assert_eq!(
        request_state(&store, &b, &unclaimed.id)?,
        RequestState::Completed
    );
    assert!(store.queued(Some(&b))?.is_empty());
    assert!(
        store
            .take_peers(&b, None)?
            .0
            .iter()
            .any(|event| event.request_id.as_deref() == Some(unclaimed.id.as_str()))
    );
    assert_eq!(
        request_state(&store, &c, &claimed.id)?,
        RequestState::Queued
    );
    assert_eq!(store.queued(Some(&c))?.len(), 1);
    assert!(!store.has_pending_peers(&c)?);
    Ok(())
}

fn retire(store: &mut Store, id: &str) -> Result<()> {
    store.patch(json!({"id": id, "placement": "retired"}))?;
    Ok(())
}

fn request_from(store: &mut Store, id: &str, sender: &str) -> Result<()> {
    store.enqueue_request(
        id,
        "Pick this up again".into(),
        Vec::new(),
        Vec::new(),
        Caller::Thread {
            thread: sender.into(),
        },
        None,
    )?;
    Ok(())
}

#[test]
fn a_thread_acting_for_the_user_reopens_a_retired_thread_with_a_request() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let chief = thread(&mut store)?;
    let worker = thread(&mut store)?;
    let mut acting = store.thread(&chief)?;
    acting.delegate = true;
    store.save_thread(&acting)?;
    retire(&mut store, &worker)?;
    request_from(&mut store, &worker, &chief)?;
    assert_eq!(store.thread(&worker)?.placement, Placement::Active);
    assert_eq!(store.queued(Some(&worker))?.len(), 1);
    Ok(())
}

#[test]
fn a_parent_or_the_thread_it_reports_to_reopens_a_retired_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = thread(&mut store)?;
    let child = thread(&mut store)?;
    let mut retired = store.thread(&child)?;
    retired.parent = Some(parent.clone());
    retired.placement = Placement::Retired;
    store.save_thread(&retired)?;
    request_from(&mut store, &child, &parent)?;
    assert_eq!(store.thread(&child)?.placement, Placement::Active);
    assert_eq!(store.queued(Some(&child))?.len(), 1);

    let captain = thread(&mut store)?;
    let worker = thread(&mut store)?;
    let mut reporting = store.thread(&worker)?;
    reporting.reports_to = Some(captain.clone());
    store.save_thread(&reporting)?;
    retire(&mut store, &worker)?;
    request_from(&mut store, &worker, &captain)?;
    assert_eq!(store.thread(&worker)?.placement, Placement::Active);
    Ok(())
}

#[test]
fn a_thread_acting_for_the_user_reopens_a_finished_child_and_its_retired_parent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    accept(&mut store, &child, Caller::User)?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    store.finish_delegation(&child, Some(&parent))?;
    retire(&mut store, &parent)?;
    let stranger = thread(&mut store)?;
    let error = request_from(&mut store, &child, &stranger)
        .unwrap_err()
        .to_string();
    assert!(error.contains("Restore the parent thread"), "{error}");
    let chief = thread(&mut store)?;
    let mut acting = store.thread(&chief)?;
    acting.delegate = true;
    store.save_thread(&acting)?;
    request_from(&mut store, &child, &chief)?;
    assert_eq!(store.thread(&child)?.placement, Placement::Active);
    assert_eq!(store.thread(&parent)?.placement, Placement::Active);
    assert_eq!(store.queued(Some(&child))?.len(), 1);
    Ok(())
}

#[test]
fn an_unrelated_thread_cannot_reopen_a_retired_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let stranger = thread(&mut store)?;
    let worker = thread(&mut store)?;
    retire(&mut store, &worker)?;
    let error = request_from(&mut store, &worker, &stranger)
        .unwrap_err()
        .to_string();
    assert!(error.contains("is retired"), "{error}");
    assert!(error.contains(&stranger), "{error}");
    assert_eq!(store.thread(&worker)?.placement, Placement::Retired);
    assert!(store.queued(Some(&worker))?.is_empty());
    let event = store.post_peer(&worker, &stranger, None, PeerKind::Message, "hello");
    assert!(event.is_err(), "an event never reopens a retired thread");
    Ok(())
}

#[test]
fn a_thread_callers_request_completes_at_the_reply_though_the_recipient_still_delegates()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let a = thread(&mut store)?;
    let b = thread(&mut store)?;
    let input = accept(&mut store, &b, Caller::Thread { thread: a.clone() })?;

    let refused = store
        .enqueue_request(
            &a,
            "Back to A".into(),
            Vec::new(),
            Vec::new(),
            Caller::Thread { thread: b.clone() },
            None,
        )
        .unwrap_err();
    assert!(
        refused.to_string().contains("caller cycle"),
        "A waits on B, so B's request to A is a cycle: {refused}"
    );

    let c = thread(&mut store)?;
    store.enqueue_request(
        &c,
        "Help B".into(),
        Vec::new(),
        Vec::new(),
        Caller::Thread { thread: b.clone() },
        None,
    )?;
    store.event(&json!({"kind":"item","threadId":b,"item":{
        "id":"b-final","threadId":b,"kind":"assistant","state":"complete","text":"Done"
    }}))?;
    let mut reply = json!({"kind":"reply","threadId":b,"inputId":input,"itemId":"b-final"});
    store.address_reply(&b, &mut reply)?;
    store.event(&reply)?;
    store.event(&json!({"kind":"status","threadId":b,"status":"idle"}))?;
    assert_eq!(store.thread(&b)?.status, Status::Delegating);
    assert!(
        store.requests(&b, RequestState::Active)?.is_empty(),
        "B's reply completes A's request though B still waits on C"
    );
    assert_eq!(store.take_peers(&a, None)?.0[0].text, "Done");

    let (back, _) = store.enqueue_request(
        &a,
        "Back to A".into(),
        Vec::new(),
        Vec::new(),
        Caller::Thread { thread: b.clone() },
        None,
    )?;

    assert_eq!(back.from.as_deref(), Some(b.as_str()));
    Ok(())
}

#[test]
fn each_reply_completes_only_the_request_its_turn_answered() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (caller, worker, helper) = (
        thread(&mut store)?,
        thread(&mut store)?,
        thread(&mut store)?,
    );
    store.enqueue_request(
        &helper,
        "Keep the worker delegating".into(),
        Vec::new(),
        Vec::new(),
        Caller::Thread {
            thread: worker.clone(),
        },
        None,
    )?;
    let mut requests = Vec::new();
    for _ in 0..3 {
        let (request, _) = store.enqueue_request(
            &worker,
            "Report".into(),
            Vec::new(),
            Vec::new(),
            Caller::Thread {
                thread: caller.clone(),
            },
            None,
        )?;
        requests.push(request.id);
    }
    for (turn, request) in requests.iter().enumerate() {
        store.claim_queued(&worker, Some(request))?;
        store.event(&json!({"kind":"modelItem","threadId":worker,"item":{"type":"message","id":request,"role":"user","content":[{"type":"input_text","text":"Report"}]}}))?;
        store.event(&json!({"kind":"status","threadId":worker,"status":"running","turn":true}))?;
        let text = format!("Answer {turn}");
        store.event(&json!({"kind":"item","threadId":worker,"item":{
            "id":format!("answer-{turn}"),"threadId":worker,"kind":"assistant","state":"complete","text":text
        }}))?;
        store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
        assert_eq!(store.thread(&worker)?.status, Status::Delegating);
        let open: Vec<String> = requests[turn + 1..]
            .iter()
            .filter(|id| {
                request_state(&store, &worker, id)
                    .is_ok_and(|state| state != RequestState::Completed)
            })
            .cloned()
            .collect();
        assert_eq!(
            open,
            requests[turn + 1..],
            "turn {turn}: the other requests stay open"
        );
        let results = store.take_peers(&caller, None)?.0;
        assert_eq!(results.len(), 1, "turn {turn}: one result");
        assert_eq!(results[0].request_id.as_deref(), Some(request.as_str()));
        assert_eq!(results[0].text, text);
    }
    Ok(())
}

#[test]
fn one_reply_that_completes_three_requests_journals_one_replied_row() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (caller, worker) = (thread(&mut store)?, thread(&mut store)?);
    let mut requests = Vec::new();
    for _ in 0..3 {
        let (request, _) = store.enqueue_request(
            &worker,
            "Report".into(),
            Vec::new(),
            Vec::new(),
            Caller::Thread {
                thread: caller.clone(),
            },
            None,
        )?;
        requests.push(request.id);
    }
    for request in &requests {
        store.claim_queued(&worker, Some(request))?;
        store.event(&json!({"kind":"modelItem","threadId":worker,"item":{"type":"message","id":request,"role":"user","content":[{"type":"input_text","text":"Report"}]}}))?;
    }
    store.event(&json!({"kind":"status","threadId":worker,"status":"running","turn":true}))?;
    store.event(&json!({"kind":"item","threadId":worker,"item":{
        "id":"answer","threadId":worker,"kind":"assistant","state":"complete","text":"All three done"
    }}))?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
    for request in &requests {
        assert_eq!(
            request_state(&store, &worker, request)?,
            RequestState::Completed
        );
    }
    let replied = crate::store::rows(
        &store.conn,
        "SELECT json_object('text',text,'data',json(data)) FROM journal WHERE thread_id=?1 AND kind='replied'",
        [&worker],
    )?;
    assert_eq!(
        replied.len(),
        1,
        "one reply is one journal row: {replied:?}"
    );
    assert_eq!(replied[0]["text"], "All three done");
    assert_eq!(replied[0]["data"]["itemId"], "answer");
    assert_eq!(replied[0]["data"]["requestIds"], json!(requests));
    assert_eq!(replied[0]["data"]["caller"], json!(caller));
    Ok(())
}

#[test]
fn one_reply_that_completes_three_requests_from_one_caller_delivers_one_result() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (caller, worker) = (thread(&mut store)?, thread(&mut store)?);
    let mut requests = Vec::new();
    for _ in 0..3 {
        let (request, _) = store.enqueue_request(
            &worker,
            "Report".into(),
            Vec::new(),
            Vec::new(),
            Caller::Thread {
                thread: caller.clone(),
            },
            None,
        )?;
        requests.push(request.id);
    }
    for request in &requests {
        store.claim_queued(&worker, Some(request))?;
        store.event(&json!({"kind":"modelItem","threadId":worker,"item":{"type":"message","id":request,"role":"user","content":[{"type":"input_text","text":"Report"}]}}))?;
    }
    store.event(&json!({"kind":"status","threadId":worker,"status":"running","turn":true}))?;
    store.event(&json!({"kind":"item","threadId":worker,"item":{
        "id":"answer","threadId":worker,"kind":"assistant","state":"complete","text":"All three done"
    }}))?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
    for request in &requests {
        assert_eq!(
            request_state(&store, &worker, request)?,
            RequestState::Completed
        );
    }
    let results = store.take_peers(&caller, None)?.0;
    let texts: Vec<_> = results.iter().map(|event| event.text.as_str()).collect();
    assert_eq!(
        texts,
        ["All three done"],
        "one reply is one result for its caller"
    );
    Ok(())
}

#[test]
fn a_parents_thread_caller_gets_its_reply_while_the_child_is_unaccepted() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, _child) = family(&mut store)?;
    let caller = thread(&mut store)?;
    accept(
        &mut store,
        &parent,
        Caller::Thread {
            thread: caller.clone(),
        },
    )?;
    store.event(&json!({"kind":"item","threadId":parent,"item":{
        "id":"interim","threadId":parent,"kind":"assistant","state":"complete","text":"Started the child"
    }}))?;
    store.event(&json!({"kind":"status","threadId":parent,"status":"idle"}))?;
    assert_eq!(
        store.thread(&parent)?.status,
        Status::Delegating,
        "the child keeps the parent delegating"
    );
    assert!(store.requests(&parent, RequestState::Active)?.is_empty());
    assert_eq!(
        store.take_peers(&caller, None)?.0[0].text,
        "Started the child"
    );
    Ok(())
}

#[test]
fn a_parents_requests_to_its_delegated_child_wait_for_the_childs_own_children() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let grandchild = thread(&mut store)?;
    let warp = store.thread(&child)?.warp;
    store.assign_warp(&grandchild, warp.as_deref())?;
    store.delegate(&grandchild, &child)?;
    accept(
        &mut store,
        &grandchild,
        Caller::Thread {
            thread: child.clone(),
        },
    )?;
    let first = accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    let second = accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    store.event(&json!({"kind":"item","threadId":child,"item":{
        "id":"interim","threadId":child,"kind":"assistant","state":"complete","text":"Started"
    }}))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    assert_eq!(store.thread(&child)?.status, Status::Delegating);
    assert_eq!(
        store.requests(&child, RequestState::Active)?.len(),
        2,
        "both wait for the grandchild"
    );
    store.event(&json!({"kind":"status","threadId":grandchild,"status":"idle"}))?;
    store.finish_delegation(&grandchild, Some(&child))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"running","turn":true}))?;
    store.event(&json!({"kind":"item","threadId":child,"item":{
        "id":"final","threadId":child,"kind":"assistant","state":"complete","text":"All done"
    }}))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    let results: Vec<(String, String)> = store
        .take_peers(&parent, None)?
        .0
        .into_iter()
        .map(|event| (event.request_id.unwrap_or_default(), event.text))
        .collect();
    assert_eq!(
        results.len(),
        1,
        "both complete; the parent gets the reply once: {results:?}"
    );
    assert!([&first, &second].contains(&&results[0].0));
    assert_eq!(results[0].1, "All done", "with the latest reply");
    Ok(())
}

#[test]
fn a_delegated_childs_request_to_its_waiting_parent_is_refused_until_its_subtree_finishes()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let grandchild = thread(&mut store)?;
    let warp = store.thread(&child)?.warp;
    store.assign_warp(&grandchild, warp.as_deref())?;
    store.delegate(&grandchild, &child)?;
    accept(
        &mut store,
        &grandchild,
        Caller::Thread {
            thread: child.clone(),
        },
    )?;
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    assert_eq!(store.thread(&child)?.status, Status::Delegating);
    let back = |store: &mut Store| {
        store.enqueue_request(
            &parent,
            "Back to the parent".into(),
            Vec::new(),
            Vec::new(),
            Caller::Thread {
                thread: child.clone(),
            },
            None,
        )
    };
    let refused = back(&mut store).unwrap_err();
    assert!(
        refused.to_string().contains("caller cycle"),
        "the parent still waits on the child's subtree: {refused}"
    );
    store.event(&json!({"kind":"status","threadId":grandchild,"status":"idle"}))?;
    store.finish_delegation(&grandchild, Some(&child))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"running","turn":true}))?;
    store.event(&json!({"kind":"item","threadId":child,"item":{
        "id":"done","threadId":child,"kind":"assistant","state":"complete","text":"Done"
    }}))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    back(&mut store)?;
    Ok(())
}

#[test]
fn a_request_has_one_result_and_a_later_reply_sends_nothing_on_its_own() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (a, b, c) = (
        thread(&mut store)?,
        thread(&mut store)?,
        thread(&mut store)?,
    );
    let input = accept(&mut store, &b, Caller::Thread { thread: a.clone() })?;
    accept(&mut store, &c, Caller::Thread { thread: b.clone() })?;
    let reply = |store: &mut Store, id: &str, text: &str| -> Result<()> {
        store.event(&json!({"kind":"item","threadId":b,"item":{
            "id":id,"threadId":b,"kind":"assistant","state":"complete","text":text
        }}))?;
        store.event(&json!({"kind":"status","threadId":b,"status":"idle"}))?;
        Ok(())
    };
    let mut first = json!({"kind":"reply","threadId":b,"inputId":input,"itemId":"b-first"});
    store.event(&json!({"kind":"item","threadId":b,"item":{
        "id":"b-first","threadId":b,"kind":"assistant","state":"complete","text":"Started"
    }}))?;
    store.address_reply(&b, &mut first)?;
    store.event(&first)?;
    store.event(&json!({"kind":"status","threadId":b,"status":"idle"}))?;
    assert_eq!(store.thread(&b)?.status, Status::Delegating);
    let results = store.take_peers(&a, None)?.0;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].text, "Started");

    store.event(&json!({"kind":"status","threadId":c,"status":"idle"}))?;
    store.event(&json!({"kind":"status","threadId":b,"status":"running","turn":true}))?;
    reply(&mut store, "b-later", "C finished")?;
    assert!(
        store.take_peers(&a, None)?.0.is_empty(),
        "the request already has its result; B sends anything later itself"
    );
    Ok(())
}

/// A persistent child delivers a finite report and is idle. The parent must
/// be able to accept that one delivery without retiring the child, so the
/// completion guard stops naming it and the child's mission continues.
fn delivered(store: &mut Store, parent: &str, child: &str, text: &str) -> Result<String> {
    let request = accept(
        store,
        child,
        Caller::Thread {
            thread: parent.to_owned(),
        },
    )?;
    let item = Uuid::new_v4().to_string();
    store.event(&json!({"kind":"item","threadId":child,"item":{"id":item,"threadId":child,"kind":"assistant","state":"complete","text":text}}))?;
    store.event(&json!({"kind":"reply","threadId":child,"inputId":request,"itemId":item}))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    Ok(request)
}

fn standing_family(store: &mut Store) -> Result<(String, String)> {
    let (parent, child) = family(store)?;
    store.set_persistent(&child, Some(crate::model::Persistence::new(600)))?;
    Ok((parent, child))
}

#[test]
fn acknowledging_a_delivery_keeps_a_standing_child_delegated_and_alive() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = standing_family(&mut store)?;
    let request = delivered(&mut store, &parent, &child, "First report is ready.")?;
    let ready = store.thread(&child)?;
    assert_eq!(ready.status, Status::Idle);
    assert_eq!(ready.delegation, Some(Delegation::ResultReady));
    let first = ready
        .delivery
        .clone()
        .expect("a reviewable result names its delivery");
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    assert!(!store.unresolved_work(&child)?);
    assert_eq!(store.pending_reviews(&parent)?, vec![child.clone()]);
    assert_eq!(store.details(&child)?["thread"]["delivery"], first);
    let results = store.take_peers(&parent, None)?.0;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].request_id.as_deref(), Some(request.as_str()));

    assert!(
        store
            .acknowledge_result(&child, "unrelated", &first)
            .is_err(),
        "only the parent acknowledges"
    );
    let acknowledged = store.acknowledge_result(&child, &parent, &first)?;
    assert_eq!(acknowledged.delegation, Some(Delegation::ResultReady));
    assert!(!acknowledged.awaiting_review());
    assert!(acknowledged.delivery.is_none());
    assert_eq!(acknowledged.acknowledged.as_deref(), Some(first.as_str()));
    assert_eq!(acknowledged.parent.as_deref(), Some(parent.as_str()));
    assert_eq!(acknowledged.placement, Placement::Active);
    assert_eq!(
        acknowledged
            .persistent
            .map(|persistent| persistent.tick_secs),
        Some(600)
    );
    assert!(
        store.pending_reviews(&parent)?.is_empty(),
        "the completion guard no longer names the child"
    );
    assert!(
        store.unresolved_children(&parent)?,
        "a working child is still delegated: the parent keeps delegating, it just has nothing to review"
    );
    let error = store
        .acknowledge_result(&child, &parent, &first)
        .unwrap_err()
        .to_string();
    assert!(error.contains("no result awaiting review"), "{error}");

    // The acknowledgement is recorded on the thread, so it survives a restart.
    drop(store);
    let mut store = Store::open(root.path())?;
    let reopened = store.thread(&child)?;
    assert_eq!(reopened.delegation, Some(Delegation::ResultReady));
    assert!(reopened.delivery.is_none());
    assert!(!reopened.awaiting_review());
    assert!(store.pending_reviews(&parent)?.is_empty());
    let journal = store.details(&child)?["journal"].clone();
    assert!(
        journal
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["kind"] == "acknowledged" && entry["data"]["delivery"] == first),
        "{journal}"
    );

    // A second delivery is a new result: it awaits its own review, the
    // stale id is refused, and the new one acknowledges once.
    delivered(&mut store, &parent, &child, "Second report is ready.")?;
    let again = store.thread(&child)?;
    assert_eq!(again.delegation, Some(Delegation::ResultReady));
    assert_eq!(store.pending_reviews(&parent)?, vec![child.clone()]);
    let second = again.delivery.clone().unwrap();
    assert_ne!(second, first);
    let stale = store
        .acknowledge_result(&child, &parent, &first)
        .unwrap_err()
        .to_string();
    assert!(stale.contains("not the result awaiting review"), "{stale}");
    assert_eq!(
        store.thread(&child)?.delegation,
        Some(Delegation::ResultReady)
    );
    let acknowledged = store.acknowledge_result(&child, &parent, &second)?;
    assert_eq!(acknowledged.delegation, Some(Delegation::ResultReady));
    assert!(!acknowledged.awaiting_review());
    assert!(acknowledged.delivery.is_none());
    assert!(store.pending_reviews(&parent)?.is_empty());

    // Ending the delegation still retires, exactly as before.
    store.event(&json!({"kind":"item","threadId":child,"item":{"id":"last","threadId":child,"kind":"assistant","state":"complete","text":"Mission complete."}}))?;
    let finished = store.finish_delegation(&child, Some(&parent))?;
    assert_eq!(finished.delegation, Some(Delegation::Finished));
    assert_eq!(finished.placement, Placement::Retired);
    Ok(())
}

#[test]
fn a_result_replaced_before_acknowledgement_keeps_awaiting_review() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = standing_family(&mut store)?;
    delivered(&mut store, &parent, &child, "Report A.")?;
    let reviewed = store.thread(&child)?.delivery.unwrap();
    // The parent reviewed A; before it acknowledges, B arrives and completes.
    delivered(&mut store, &parent, &child, "Report B.")?;
    let current = store.thread(&child)?.delivery.unwrap();
    assert_ne!(current, reviewed);
    let error = store
        .acknowledge_result(&child, &parent, &reviewed)
        .unwrap_err()
        .to_string();
    assert!(error.contains(&current), "{error}");
    assert_eq!(store.pending_reviews(&parent)?, vec![child.clone()]);
    assert_eq!(
        store.thread(&child)?.delivery.as_deref(),
        Some(current.as_str())
    );
    store.acknowledge_result(&child, &parent, &current)?;
    assert!(store.pending_reviews(&parent)?.is_empty());
    Ok(())
}

#[test]
fn a_cancelled_queued_request_is_a_reviewable_delivery_too() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = standing_family(&mut store)?;
    let (message, _) = store.enqueue_request(
        &child,
        "Later task".into(),
        Vec::new(),
        Vec::new(),
        Caller::Thread {
            thread: parent.clone(),
        },
        None,
    )?;
    assert_eq!(store.thread(&child)?.delegation, Some(Delegation::Working));
    store.delete_queued(&child, &message.id)?;
    let ready = store.thread(&child)?;
    assert_eq!(ready.delegation, Some(Delegation::ResultReady));
    let delivery = ready
        .delivery
        .clone()
        .expect("cancellation stamps a delivery");
    assert_eq!(store.pending_reviews(&parent)?, vec![child.clone()]);
    assert!(
        !ready.armed_tick(),
        "queuing cleared the standing child's tick and cancelling did not restore it"
    );
    let acknowledged = store.acknowledge_result(&child, &parent, &delivery)?;
    assert_eq!(acknowledged.delegation, Some(Delegation::ResultReady));
    assert!(!acknowledged.awaiting_review());
    assert!(store.pending_reviews(&parent)?.is_empty());
    assert!(
        acknowledged.armed_tick(),
        "acknowledging a standing child with no deadline arms its tick: {acknowledged:?}"
    );
    assert!(!store.wake_requests_due("2099-01-01T00:00:00Z")?.is_empty());
    Ok(())
}

/// What a daemon from before deliveries sees after an acknowledgement: an
/// idle persistent `ResultReady` child with no delivery. Its own rules
/// schedule that state (`sleep_ready` admits a persistent `ResultReady`
/// child), so a rollback keeps ticking it through a peer-only wake that
/// clears the armed tick; it merely shows the child as reviewable again.
#[test]
fn an_acknowledged_child_stays_schedulable_by_the_rules_from_before_deliveries() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = standing_family(&mut store)?;
    delivered(&mut store, &parent, &child, "Report.")?;
    let delivery = store.thread(&child)?.delivery.unwrap();
    let acknowledged = store.acknowledge_result(&child, &parent, &delivery)?;
    assert_eq!(acknowledged.delegation, Some(Delegation::ResultReady));
    assert!(acknowledged.delivery.is_none());
    assert!(acknowledged.armed_tick());
    // The rules a pre-delivery daemon applies, with the delivery field
    // unknown to it: the state is admitted by persistence alone.
    let mut as_old_daemon_sees_it = acknowledged.clone();
    as_old_daemon_sees_it.delivery = None;
    assert!(store.sleep_ready(&as_old_daemon_sees_it, false)?);
    // A peer-only wake clears the tick; when the turn ends idle with no
    // request to settle, the old rules re-arm it.
    let mut woken = as_old_daemon_sees_it;
    woken.sleep = None;
    woken.peer_only = true;
    woken.status = Status::Running;
    woken.active_turn = true;
    store.save_thread(&woken)?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    let idle = store.thread(&child)?;
    assert_eq!(idle.delegation, Some(Delegation::ResultReady));
    assert!(idle.armed_tick(), "{idle:?}");
    assert_eq!(store.wake_requests_due("2099-01-01T00:00:00Z")?.len(), 1);
    Ok(())
}

#[test]
fn an_acknowledged_standing_child_keeps_ticking_after_a_peer_wake() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = standing_family(&mut store)?;
    delivered(&mut store, &parent, &child, "Report.")?;
    let delivery = store.thread(&child)?.delivery.unwrap();
    store.acknowledge_result(&child, &parent, &delivery)?;
    assert!(
        store.thread(&child)?.armed_tick(),
        "the tick armed at the idle survives acknowledgement"
    );
    // A peer event wakes the child for a turn with no request; when it
    // ends idle the tick must re-arm, since nothing awaits review.
    let mut woken = store.thread(&child)?;
    woken.sleep = None;
    woken.peer_only = true;
    woken.status = Status::Running;
    woken.active_turn = true;
    store.save_thread(&woken)?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    let idle = store.thread(&child)?;
    assert_eq!(idle.status, Status::Idle);
    assert!(!idle.awaiting_review(), "{idle:?}");
    assert!(idle.armed_tick(), "{idle:?}");
    // Changing the interval re-arms as well.
    let changed = store.set_persistent(&child, Some(crate::model::Persistence::new(120)))?;
    assert!(changed.armed_tick(), "{changed:?}");
    // But a child that still holds an unreviewed result does not tick on
    // this path any differently than before.
    delivered(&mut store, &parent, &child, "Another report.")?;
    assert_eq!(
        store.thread(&child)?.delegation,
        Some(Delegation::ResultReady)
    );
    assert!(store.thread(&child)?.armed_tick());
    Ok(())
}

#[test]
fn acknowledging_refuses_unfinished_work() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let error = store
        .acknowledge_result(&child, &parent, "anything")
        .unwrap_err()
        .to_string();
    assert!(error.contains("no result awaiting review"), "{error}");
    delivered(&mut store, &parent, &child, "Report.")?;
    let ready = store.thread(&child)?;
    assert_eq!(ready.delegation, Some(Delegation::ResultReady));
    let delivery = ready.delivery.clone().unwrap();
    for blocker in ["running", "active_turn", "tools", "waiting_on_tools"] {
        let mut busy = ready.clone();
        match blocker {
            "running" => busy.status = Status::Running,
            "active_turn" => busy.active_turn = true,
            "tools" => busy.running_tools.push("bash".into()),
            "waiting_on_tools" => busy.waiting_on_tools = true,
            _ => unreachable!(),
        }
        store.save_thread(&busy)?;
        let error = store
            .acknowledge_result(&child, &parent, &delivery)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("running or unresolved work"),
            "{blocker}: {error}"
        );
    }
    store.save_thread(&ready)?;
    // Queued work supersedes the result awaiting review: nothing is
    // reviewable until the child settles again, and then it is a new
    // delivery, so the parent's earlier review no longer applies.
    store.enqueue(&child, "Next task".into(), Vec::new(), Vec::new())?;
    let superseded = store.thread(&child)?;
    assert_eq!(superseded.delegation, Some(Delegation::Working));
    assert!(superseded.delivery.is_none());
    let error = store
        .acknowledge_result(&child, &parent, &delivery)
        .unwrap_err()
        .to_string();
    assert!(error.contains("running or unresolved work"), "{error}");
    let queued = store.queued(Some(&child))?;
    store.delete_queued(&child, &queued[0].id)?;
    let settled = store.thread(&child)?;
    assert_eq!(settled.delegation, Some(Delegation::ResultReady));
    let renewed = settled.delivery.unwrap();
    assert_ne!(renewed, delivery);
    let stale = store
        .acknowledge_result(&child, &parent, &delivery)
        .unwrap_err()
        .to_string();
    assert!(stale.contains("not the result awaiting review"), "{stale}");
    store.acknowledge_result(&child, &parent, &renewed)?;
    assert!(store.pending_reviews(&parent)?.is_empty());
    Ok(())
}

/// A standing child, such as a captain, delivers a result while a request
/// it sent to its own worker is still open, and its turn ends without a
/// running status. The parent is asked to review that result, so it must be
/// able to acknowledge it; only finishing, which ends the delegation, waits
/// for the child's own work.
#[test]
fn a_child_with_open_outgoing_work_can_be_acknowledged_but_not_finished() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = standing_family(&mut store)?;
    let worker = thread(&mut store)?;
    let request = accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    let outgoing = accept(
        &mut store,
        &worker,
        Caller::Thread {
            thread: child.clone(),
        },
    )?;
    store.event(&json!({"kind":"item","threadId":child,"item":{"id":"report","threadId":child,"kind":"assistant","state":"complete","text":"Report; the worker is still on it."}}))?;
    store.event(&json!({"kind":"reply","threadId":child,"inputId":request,"itemId":"report"}))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"failed"}))?;
    let ready = store.thread(&child)?;
    assert_eq!(ready.status, Status::Failed);
    assert!(ready.awaiting_review());
    assert!(store.unresolved_work(&child)?);
    assert_eq!(store.pending_reviews(&parent)?, vec![child.clone()]);
    let delivery = ready.delivery.clone().unwrap();
    let error = store
        .finish_delegation(&child, Some(&parent))
        .unwrap_err()
        .to_string();
    assert!(error.contains("running or unresolved work"), "{error}");
    let acknowledged = store.acknowledge_result(&child, &parent, &delivery)?;
    assert!(!acknowledged.awaiting_review());
    assert!(store.pending_reviews(&parent)?.is_empty());
    assert!(store.unresolved_work(&child)?);
    let error = store
        .finish_delegation(&child, Some(&parent))
        .unwrap_err()
        .to_string();
    assert!(error.contains("running or unresolved work"), "{error}");

    // Once the worker answers and the child reads the result, the child
    // has no open work left and the parent can end the delegation.
    store.event(&json!({"kind":"item","threadId":worker,"item":{"id":"done","threadId":worker,"kind":"assistant","state":"complete","text":"Done."}}))?;
    store.event(&json!({"kind":"reply","threadId":worker,"inputId":outgoing,"itemId":"done"}))?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
    assert!(!store.unresolved_work(&child)?);
    store.take_peers(&child, None)?;
    let finished = store.finish_delegation(&child, Some(&parent))?;
    assert_eq!(finished.delegation, Some(Delegation::Finished));
    Ok(())
}

/// A result counts as awaiting the parent's review only while the parent
/// can accept it: a child holding unread input will run again, so its
/// result is neither acknowledgeable nor named to the parent until then.
#[test]
fn a_child_with_pending_input_is_not_awaiting_review_until_it_settles() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = standing_family(&mut store)?;
    let worker = thread(&mut store)?;
    delivered(&mut store, &parent, &child, "Report.")?;
    let delivery = store.thread(&child)?.delivery.unwrap();
    store.post_peer(&child, &worker, None, PeerKind::Message, "Worker update")?;
    assert!(store.thread(&child)?.awaiting_review());
    assert!(store.pending_reviews(&parent)?.is_empty());
    let error = store
        .acknowledge_result(&child, &parent, &delivery)
        .unwrap_err()
        .to_string();
    assert!(error.contains("running or unresolved work"), "{error}");
    store.take_peers(&child, None)?;
    assert_eq!(store.pending_reviews(&parent)?, vec![child.clone()]);
    store.acknowledge_result(&child, &parent, &delivery)?;
    assert!(store.pending_reviews(&parent)?.is_empty());
    Ok(())
}

#[test]
fn a_never_delivered_standing_child_does_not_tick_but_an_acknowledged_one_does() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    // Working, no delivery, no request: delegated but never delivered.
    let armed = store.set_persistent(&child, Some(crate::model::Persistence::new(600)))?;
    assert!(armed.sleep.is_none(), "{armed:?}");
    delivered(&mut store, &parent, &child, "Report.")?;
    let delivery = store.thread(&child)?.delivery.unwrap();
    let acknowledged = store.acknowledge_result(&child, &parent, &delivery)?;
    assert!(acknowledged.armed_tick(), "{acknowledged:?}");
    // New work takes the child out of the settled state until it settles again.
    accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    let working = store.thread(&child)?;
    assert_eq!(working.delegation, Some(Delegation::Working));
    assert!(working.delivery.is_none());
    assert!(working.sleep.is_none());
    Ok(())
}

#[test]
fn a_reopened_finished_ancestor_awaits_review_with_a_fresh_delivery() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    // The child delivers and is acknowledged; then it delegates a
    // grandchild, and both finish.
    delivered(&mut store, &parent, &child, "Child report.")?;
    let old = store.thread(&child)?.delivery.unwrap();
    store.acknowledge_result(&child, &parent, &old)?;
    let grandchild = thread(&mut store)?;
    let warp = store.thread(&child)?.warp;
    store.assign_warp(&grandchild, warp.as_deref())?;
    store.delegate(&grandchild, &child)?;
    store.event(&json!({"kind":"item","threadId":grandchild,"item":{"id":"g","threadId":grandchild,"kind":"assistant","state":"complete","text":"Grandchild done."}}))?;
    store.finish_delegation(&grandchild, Some(&child))?;
    store.event(&json!({"kind":"item","threadId":child,"item":{"id":"c","threadId":child,"kind":"assistant","state":"complete","text":"Child done."}}))?;
    let finished = store.finish_delegation(&child, Some(&parent))?;
    assert_eq!(finished.placement, Placement::Retired);
    assert!(finished.delivery.is_none());
    // The user sends the retired grandchild more work: its finished
    // ancestor is reopened and awaits review again, under a new delivery.
    store.enqueue(&grandchild, "More work".into(), Vec::new(), Vec::new())?;
    let reopened = store.thread(&child)?;
    assert_eq!(reopened.placement, Placement::Active);
    assert_eq!(reopened.delegation, Some(Delegation::ResultReady));
    let fresh = reopened
        .delivery
        .expect("a reopened ancestor stamps a delivery");
    assert_ne!(fresh, old);
    // Settle the grandchild's new work so only the stale id stands in the way.
    let queued = store.queued(Some(&grandchild))?;
    store.delete_queued(&grandchild, &queued[0].id)?;
    store.event(&json!({"kind":"item","threadId":grandchild,"item":{"id":"g2","threadId":grandchild,"kind":"assistant","state":"complete","text":"Grandchild done again."}}))?;
    store.finish_delegation(&grandchild, Some(&child))?;
    store.take_peers(&child, None)?;
    assert_eq!(
        store.thread(&child)?.delivery.as_deref(),
        Some(fresh.as_str()),
        "settling the grandchild does not replace the ancestor's reviewable delivery"
    );
    let stale = store
        .acknowledge_result(&child, &parent, &old)
        .unwrap_err()
        .to_string();
    assert!(stale.contains("not the result awaiting review"), "{stale}");
    let acknowledged = store.acknowledge_result(&child, &parent, &fresh)?;
    assert_eq!(acknowledged.delegation, Some(Delegation::ResultReady));
    assert!(!acknowledged.awaiting_review());
    assert_eq!(acknowledged.placement, Placement::Active);
    Ok(())
}

#[test]
fn an_imported_result_awaiting_review_gets_a_delivery_without_reopening() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = standing_family(&mut store)?;
    delivered(&mut store, &parent, &child, "Old-format report.")?;
    // The child moves to another host, which ran a version before
    // deliveries had ids, and comes back from there.
    let mut away = store.thread(&child)?;
    away.lease += 1;
    away.moved_to = Some(crate::model::MovedTo {
        host: "elsewhere".into(),
        name: "Desk".into(),
        at: store.now()?,
        pending: false,
    });
    store.save_thread(&away)?;
    let mut archive = store.manifest(&child)?;
    archive["details"]["thread"]
        .as_object_mut()
        .unwrap()
        .remove("delivery");
    archive["details"]["thread"]["lease"] = json!(away.lease + 1);
    let (_, imported) = store.import_thread(&archive, "elsewhere", "Desk")?;
    assert_eq!(imported.delegation, Some(Delegation::ResultReady));
    let delivery = imported
        .delivery
        .expect("import stamps a delivery for an old-format result");
    let acknowledged = store.acknowledge_result(&child, &parent, &delivery)?;
    assert_eq!(acknowledged.delegation, Some(Delegation::ResultReady));
    assert!(!acknowledged.awaiting_review());
    assert_eq!(acknowledged.placement, Placement::Active);
    Ok(())
}

#[test]
fn a_result_awaiting_review_before_deliveries_had_ids_is_backfilled_on_open() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (parent, child) = {
        let mut store = Store::open(root.path())?;
        let (parent, child) = standing_family(&mut store)?;
        delivered(&mut store, &parent, &child, "Old-format report.")?;
        // Strip the id the way a pre-upgrade store would have written it.
        store.conn.execute(
            "UPDATE threads SET body=json_remove(body,'$.delivery') WHERE id=?1",
            [&child],
        )?;
        assert!(store.thread(&child)?.delivery.is_none());
        (parent, child)
    };
    let store = Store::open(root.path())?;
    let upgraded = store.thread(&child)?;
    assert_eq!(upgraded.delegation, Some(Delegation::ResultReady));
    let delivery = upgraded.delivery.expect("open backfills one stable id");
    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(
        store.thread(&child)?.delivery.as_deref(),
        Some(delivery.as_str()),
        "a second open keeps the same id"
    );
    assert_eq!(store.pending_reviews(&parent)?, vec![child.clone()]);
    let acknowledged = store.acknowledge_result(&child, &parent, &delivery)?;
    assert_eq!(acknowledged.delegation, Some(Delegation::ResultReady));
    assert!(!acknowledged.awaiting_review());
    assert_eq!(acknowledged.placement, Placement::Active);
    assert!(acknowledged.persistent.is_some());
    Ok(())
}

/// A parent on this River Pilot delegates to a child owned by a host from before
/// deliveries had ids. That child's result replicates here as `ResultReady`
/// with no delivery and no acknowledgement: it still awaits review, with no
/// id to acknowledge, and the UI shows it that way. `finish` accepts it.
#[test]
fn a_result_from_an_owner_before_deliveries_still_awaits_review() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    delivered(&mut store, &parent, &child, "Report.")?;
    // The owner's copy of the row, as an older daemon would send it.
    let mut legacy = store.thread(&child)?;
    legacy.delivery = None;
    legacy.acknowledged = None;
    store.save_thread(&legacy)?;
    assert!(legacy.awaiting_review());
    assert_eq!(
        store.pending_review_keys(&parent)?,
        vec![crate::delegation::PendingReview {
            thread: child.clone(),
            delivery: None,
        }]
    );
    let error = store
        .acknowledge_result(&child, &parent, "anything")
        .unwrap_err()
        .to_string();
    assert!(error.contains("no delivery id yet"), "{error}");
    assert_eq!(store.pending_reviews(&parent)?, vec![child.clone()]);
    Ok(())
}

/// Acknowledge A; an older daemon takes over, saves the row (dropping the
/// fields it does not know) and completes B; this River Pilot opens the store
/// again. B awaits review and gets a delivery id; A's acknowledgement does
/// not hide it.
#[test]
fn a_result_an_older_daemon_completed_after_an_acknowledgement_awaits_review() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (parent, child, first) = {
        let mut store = Store::open(root.path())?;
        let (parent, child) = standing_family(&mut store)?;
        delivered(&mut store, &parent, &child, "Report A.")?;
        let first = store.thread(&child)?.delivery.unwrap();
        store.acknowledge_result(&child, &parent, &first)?;
        assert!(!store.thread(&child)?.awaiting_review());
        // The older daemon: it serializes the thread without `delivery` or
        // `acknowledged`, and B's completion leaves it ResultReady.
        store.conn.execute(
            "UPDATE threads SET body=json_remove(body,'$.delivery','$.acknowledged') WHERE id=?1",
            [&child],
        )?;
        (parent, child, first)
    };
    let mut store = Store::open(root.path())?;
    let upgraded = store.thread(&child)?;
    assert!(upgraded.awaiting_review(), "{upgraded:?}");
    let second = upgraded.delivery.expect("B gets a delivery id on open");
    assert_ne!(second, first);
    assert_eq!(store.pending_reviews(&parent)?, vec![child.clone()]);
    let acknowledged = store.acknowledge_result(&child, &parent, &second)?;
    assert_eq!(acknowledged.acknowledged.as_deref(), Some(second.as_str()));
    assert!(!acknowledged.awaiting_review());
    Ok(())
}

/// Runs one scheduled turn on `worker`: a tick the scheduler wrote, then
/// `tool` calls when asked, then the reply.
fn scheduled_turn(store: &mut Store, worker: &str, reply: &str, tool: bool) -> Result<()> {
    let (mut request, _) = store.enqueue_request(
        worker,
        "Tick".into(),
        Vec::new(),
        Vec::new(),
        Caller::User,
        None,
    )?;
    request.scheduled = true;
    store.save_queued(&request)?;
    store.claim_queued(worker, Some(&request.id))?;
    store.event(&json!({"kind":"item","threadId":worker,"item":{
        "id":request.id,"threadId":worker,"kind":"user","state":"complete","text":"Tick","scheduled":true
    }}))?;
    store.event(&json!({"kind":"modelItem","threadId":worker,"item":{"type":"message","id":request.id,"role":"user","content":[{"type":"input_text","text":"Tick"}]}}))?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"running","turn":true}))?;
    if tool {
        store.event(&json!({"kind":"item","threadId":worker,"item":{
            "id":format!("tool-{}", request.id),"threadId":worker,"kind":"tool","state":"complete","text":"ran"
        }}))?;
    }
    store.event(&json!({"kind":"item","threadId":worker,"item":{
        "id":format!("reply-{}", request.id),"threadId":worker,"kind":"assistant","state":"complete","text":reply
    }}))?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
    Ok(())
}

#[test]
fn a_scheduled_turn_that_called_no_tool_is_journaled_idle_and_left_off_the_board() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let worker = thread(&mut store)?;
    scheduled_turn(&mut store, &worker, "Nothing new", false)?;
    scheduled_turn(&mut store, &worker, "Merged the fix", true)?;
    let replied = crate::store::rows(
        &store.conn,
        "SELECT json_object('text',text,'data',json(data)) FROM journal WHERE thread_id=?1 AND kind='replied' ORDER BY id",
        [&worker],
    )?;
    assert_eq!(
        replied.len(),
        2,
        "both replies stay in the journal: {replied:?}"
    );
    assert_eq!(replied[0]["data"]["idle"], true, "{replied:?}");
    assert_eq!(replied[1]["data"].get("idle"), None, "{replied:?}");
    let page = crate::status_board::page(
        &store.conn,
        &store.host,
        &crate::status_board::Query::default(),
    )?;
    let replies: Vec<&str> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["kind"] == "reply")
        .map(|event| event["sourceText"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        replies,
        ["Merged the fix"],
        "the board shows only the turn that did something"
    );
    Ok(())
}

/// `assign_warp` counts the warp's threads outside the moved family: run
/// again on a family that alone fills its warp, it leaves the family where
/// it stands.
#[test]
fn assigning_a_family_its_own_warp_again_leaves_the_order() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let before = thread(&mut store)?;
    let (parent, child) = family(&mut store)?;
    let after = thread(&mut store)?;
    let order = |store: &Store| -> Result<Vec<String>> {
        Ok(store
            .threads()?
            .into_iter()
            .map(|thread| thread.id)
            .collect())
    };
    let shown = vec![before, parent.clone(), child, after];
    assert_eq!(order(&store)?, shown);
    let warp = store.thread(&parent)?.warp;
    store.assign_warp(&parent, warp.as_deref())?;
    assert_eq!(order(&store)?, shown);
    Ok(())
}

/// A request held by an approval in work it delegated shows that
/// approval, which names the thread it is in.
#[test]
fn request_status_shows_an_approval_in_delegated_work() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let callee = thread(&mut store)?;
    let request = accept(&mut store, &parent, Caller::User)?;
    accept(
        &mut store,
        &callee,
        Caller::Thread {
            thread: child.clone(),
        },
    )?;
    let status = store.request_status(&parent, &request)?;
    assert!(status["approval"].is_null() && status["question"].is_null());
    store.event(&json!({"kind":"item","threadId":callee,"item":{"id":"ap","threadId":callee,"kind":"approval","state":"pending","text":"Run it?"}}))?;
    let status = store.request_status(&parent, &request)?;
    assert_eq!(status["approval"]["threadId"], callee.as_str());
    assert_eq!(status["approval"]["id"], "ap");
    Ok(())
}

/// A client with no request of its own, such as a chat at its prompt,
/// sees what waits in a thread's work all the same: an approval in a
/// callee that is no child of the thread, and then a question in a child.
#[test]
fn waiting_shows_what_holds_work_a_thread_handed_out_without_a_request() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let callee = thread(&mut store)?;
    let other = thread(&mut store)?;
    accept(
        &mut store,
        &callee,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    let waiting = store.waiting(&parent)?;
    assert!(waiting["approval"].is_null() && waiting["question"].is_null());
    // The threads that do its work are named, itself first: its child,
    // and the thread its request went to, but no other.
    let doing: Vec<String> = serde_json::from_value(waiting["threads"].clone())?;
    assert_eq!(doing[0], parent);
    assert!(doing.contains(&child) && doing.contains(&callee) && !doing.contains(&other));
    // The request it sent is named with the thread it went to and its
    // state, for a client that reports on it when it settles.
    let sent = waiting["requests"].as_array().cloned().unwrap_or_default();
    assert_eq!(sent.len(), 1, "{waiting}");
    assert_eq!(sent[0]["thread"], callee.as_str());
    assert!(
        sent[0]["id"].is_string() && sent[0]["state"] != "completed",
        "{waiting}"
    );
    assert_eq!(store.waiting(&other)?["requests"], json!([]));
    // What waits in a thread that does nothing for this one is not its.
    store.event(&json!({"kind":"item","threadId":other,"item":{"id":"no","threadId":other,"kind":"approval","state":"pending","text":"Elsewhere?"}}))?;
    assert!(store.waiting(&parent)?["approval"].is_null());
    store.event(&json!({"kind":"item","threadId":callee,"item":{"id":"ap","threadId":callee,"kind":"approval","state":"pending","text":"Run all of it?"}}))?;
    let waiting = store.waiting(&parent)?;
    assert_eq!(waiting["approval"]["threadId"], callee.as_str());
    assert_eq!(waiting["approval"]["text"], "Run all of it?");
    assert!(store.waiting(&child)?["approval"].is_null());
    assert!(store.waiting("no-such-thread").is_err());
    Ok(())
}

#[test]
fn request_status_follows_a_queued_request_to_its_cancel() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store)?;
    let message = store.enqueue(&id, "Work".into(), Vec::new(), Vec::new())?;
    let status = store.request_status(&id, &message.id)?;
    assert_eq!(status["state"], "queued");
    assert!(status["outcome"].is_null() && status["question"].is_null());
    store.delete_queued(&id, &message.id)?;
    let status = store.request_status(&id, &message.id)?;
    assert_eq!(
        (&status["state"], &status["outcome"]),
        (&json!("completed"), &json!("canceled"))
    );
    assert!(store.request_status(&id, "no-such-request").is_err());
    Ok(())
}

#[test]
fn trailing_empty_assistant_items_do_not_replace_the_real_reply_id() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let req = accept(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
    )?;
    store.event(&json!({
        "kind": "item",
        "threadId": child,
        "item": {
            "id": "real-reply",
            "threadId": child,
            "kind": "assistant",
            "state": "complete",
            "text": "Found the root cause and proposed a fix."
        }
    }))?;
    store.event(&json!({
        "kind": "reply",
        "threadId": child,
        "inputId": req,
        "itemId": "real-reply",
        "human": false
    }))?;
    // A late background tool timeout wakes the model, which ends silently with empty items.
    store.event(&json!({
        "kind": "item",
        "threadId": child,
        "item": {
            "id": "silent-1",
            "threadId": child,
            "kind": "assistant",
            "state": "complete",
            "text": ""
        }
    }))?;
    store.event(&json!({
        "kind": "item",
        "threadId": child,
        "item": {
            "id": "silent-2",
            "threadId": child,
            "kind": "assistant",
            "state": "complete",
            "text": "  \n\t "
        }
    }))?;
    store.event(&json!({"kind": "status", "threadId": child, "status": "idle"}))?;
    let status = store.request_status(&child, &req)?;
    assert_eq!(status["state"], "completed");
    assert_eq!(status["outcome"], "replied");
    assert_eq!(status["replyId"], "real-reply");
    assert_eq!(status["reply"], "Found the root cause and proposed a fix.");
    let events = store.take_peers(&parent, None)?.0;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].text, "Found the root cause and proposed a fix.");
    Ok(())
}

#[test]
fn flush_watch_outbox_and_digest_skip_deleted_threads_and_subscribers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let live_watcher = thread(&mut store)?;
    let deleted_watcher = thread(&mut store)?;
    store.subscribe(&live_watcher, WatchScope::All, None)?;
    store.subscribe(&deleted_watcher, WatchScope::All, None)?;
    store.mark_deleted(&deleted_watcher)?;

    let deleted_new = thread(&mut store)?;
    let live_new = thread(&mut store)?;
    store.watch_created(&deleted_new);
    store.watch_created(&live_new);
    store.mark_deleted(&deleted_new)?;

    let digests = store.flush_watch_outbox(None)?;
    assert_eq!(digests.len(), 1);
    assert_eq!(digests[0].0, live_watcher);
    assert_eq!(digests[0].1.from, live_new);
    assert!(
        !store.watchers(&live_new)?.contains(&deleted_watcher),
        "deleted subscriber must not appear in watchers"
    );

    // A stalled worker whose active caller was marked deleted still delivers to
    // live watchers without failing the digest batch on the deleted caller.
    let worker = thread(&mut store)?;
    let deleted_caller = thread(&mut store)?;
    accept(
        &mut store,
        &worker,
        Caller::Thread {
            thread: deleted_caller.clone(),
        },
    )?;
    store.mark_deleted(&deleted_caller)?;
    let mut stalled_worker = store.thread(&worker)?;
    stalled_worker.status = Status::Idle;
    stalled_worker.active_turn = false;
    store.save_thread(&stalled_worker)?;
    let stalled = store.watch_event(&worker, Status::Running, &status_event(Status::Idle))?;
    assert_eq!(stalled.len(), 1);
    assert_eq!(stalled[0].0, live_watcher);
    assert_eq!(stalled[0].1.from, worker);
    assert!(
        store
            .watch_digest(&deleted_new, crate::delegation::Settled::Retired)
            .is_err(),
        "direct watch_digest on a deleted thread stays rejected via writable()"
    );
    Ok(())
}
