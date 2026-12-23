use std::sync::Arc;

use anyhow::Result;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    delegation::{Caller, PeerKind, RequestState},
    model::{
        ApprovalRule, Delegation, Item, ItemKind, ItemState, Nudge, Persistence, Placement, Status,
        ThreadReminder, ThreadSleep, Workspace,
    },
    placement_undo::{self, finalize_due},
    stop_all_tests::{core_with_model, hanging_model, locked_store, reopen_with, until},
    store::Store,
};

fn place(core: &Core, id: &str, from: Placement, to: Placement, token: &str) -> Result<Value> {
    placement_undo::place(core, id, from, to, token, None, core.state.agent.epochs(id))
}

fn undo(core: &Core, id: &str, token: &str) -> Result<Value> {
    placement_undo::undo(core, id, token, None, core.state.agent.epochs(id))
}

#[derive(Default)]
struct Collected(parking_lot::Mutex<Vec<Value>>);

impl Events for Collected {
    fn emit(&self, _name: &str, payload: Value) -> Result<()> {
        self.0.lock().push(payload);
        Ok(())
    }
}

fn workspace(root: &std::path::Path) -> Workspace {
    Workspace {
        cwd: root.to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn make_core(root: &std::path::Path, store: Store) -> (Core, Arc<Collected>) {
    let install = Install {
        root: root.to_owned(),
        resource_dir: root.to_owned(),
        system_config_dir: root.to_owned(),
        version: "test".to_owned(),
    };
    let state = Arc::new(State::new(install, store, Config::default(), None).unwrap());
    let events = Arc::new(Collected::default());
    let core = Core::new(state, events.clone(), Arc::new(NoopPlatform));
    (core, events)
}

fn new_id() -> String {
    Uuid::new_v4().to_string()
}

fn create_empty(store: &mut Store, root: &std::path::Path, title: &str) -> String {
    let id = new_id();
    store.create(&id, title, workspace(root)).unwrap();
    id
}

fn create_used(store: &mut Store, root: &std::path::Path, title: &str) -> String {
    let id = create_empty(store, root, title);
    store
        .event(&json!({
            "kind": "modelItem",
            "threadId": id,
            "item": {
                "type": "message",
                "id": new_id(),
                "role": "user",
                "content": [{"type": "input_text", "text": "saved work"}]
            }
        }))
        .unwrap();
    id
}

fn ids_in(store: &Store, placement: Placement) -> Vec<String> {
    store
        .threads()
        .unwrap()
        .into_iter()
        .filter(|t| t.placement == placement && !t.deleted)
        .map(|t| t.id)
        .collect()
}

// The last pre-Undo owner's startup check for an initialized database.
// Read from a separate connection to see only committed state.
fn pre_undo_owner_accepts(root: &std::path::Path) -> Result<bool> {
    let conn = rusqlite::Connection::open_with_flags(
        root.join("threads.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    Ok((2..=6).contains(&version))
}

fn expire_token(store: &Store, token: &str) {
    store
        .conn
        .execute(
            "UPDATE placement_undos SET expires_at='2020-01-01T00:00:00.000Z' WHERE token=?1",
            [token],
        )
        .unwrap();
}

struct WaitingFixture {
    caller: String,
    id: String,
    request: String,
    question: String,
}

fn create_waiting_question_thread(store: &mut Store, root: &std::path::Path) -> WaitingFixture {
    let caller = create_used(store, root, "Caller");
    let id = create_used(store, root, "Waiting worker");
    let (message, _) = store
        .enqueue_request(
            &id,
            "Needs a decision".into(),
            Vec::new(),
            Vec::new(),
            Caller::Thread {
                thread: caller.clone(),
            },
            None,
        )
        .unwrap();
    store.claim_queued(&id, Some(&message.id)).unwrap();
    store
        .event(&json!({
            "kind": "modelItem",
            "threadId": id,
            "item": {
                "type": "message",
                "id": message.id,
                "role": "user",
                "content": [{"type": "input_text", "text": message.prompt}]
            }
        }))
        .unwrap();
    let question = store
        .ask_question(&id, json!({"questions":[{"question":"Pick an option"}]}))
        .unwrap();
    store
        .event(&json!({"threadId": id, "kind": "status", "status": "waiting"}))
        .unwrap();
    WaitingFixture {
        caller,
        id,
        request: message.id,
        question: question.id,
    }
}

#[tokio::test]
async fn retirement_and_its_store_version_commit_together_in_both_directions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let id = create_used(&mut store, root.path(), "Retire");
    let other = create_used(&mut store, root.path(), "Backlog");
    let (core, _) = make_core(root.path(), store);
    place(
        &core,
        &other,
        Placement::Active,
        Placement::Backlog,
        &new_id(),
    )?;
    assert!(pre_undo_owner_accepts(root.path())?);

    let token = new_id();
    let retire = || place(&core, &id, Placement::Active, Placement::Retired, &token);
    crate::store::fail_next_flag_schema_sync(true);
    assert!(retire().is_err());
    {
        let store = core.state.store.lock();
        assert_eq!(store.thread(&id)?.placement, Placement::Active);
        assert!(!store.has_pending_placement_undo(&id)?);
    }
    assert!(pre_undo_owner_accepts(root.path())?);
    retire()?;
    assert!(!pre_undo_owner_accepts(root.path())?);
    core.state.store.lock().set_flag(&other, "private", true)?;
    assert!(!pre_undo_owner_accepts(root.path())?);

    crate::store::fail_next_flag_schema_sync(true);
    assert!(undo(&core, &id, &token).is_err());
    {
        let store = core.state.store.lock();
        assert_eq!(store.thread(&id)?.placement, Placement::Retired);
        assert!(store.has_deferred_retirement(&id)?);
    }
    assert!(!pre_undo_owner_accepts(root.path())?);
    undo(&core, &id, &token)?;
    assert!(pre_undo_owner_accepts(root.path())?);
    let store = core.state.store.lock();
    let version: i64 = store
        .conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))?;
    assert_eq!(
        version, 3,
        "Undo must preserve the other thread's flag fence"
    );
    Ok(())
}

#[tokio::test]
async fn order_and_warp_restored_across_single_lifo_out_of_order_and_dissolved_warps() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let a = create_used(&mut store, root.path(), "A");
    let b = create_used(&mut store, root.path(), "B");
    let w1 = create_used(&mut store, root.path(), "W1");
    let w2 = create_used(&mut store, root.path(), "W2");
    let c = create_used(&mut store, root.path(), "C");
    let d = create_used(&mut store, root.path(), "D");
    let warp = store.create_warp("Alpha")?;
    store.assign_warp(&w1, Some(&warp.id))?;
    store.assign_warp(&w2, Some(&warp.id))?;
    store.arrange(Placement::Active)?;
    let initial = ids_in(&store, Placement::Active);
    assert_eq!(
        initial,
        vec![
            a.clone(),
            b.clone(),
            w1.clone(),
            w2.clone(),
            c.clone(),
            d.clone()
        ]
    );

    let (core, events) = make_core(root.path(), store);

    // Single move to Backlog and undo restores exact slot.
    let tok_b = new_id();
    let moved = place(&core, &b, Placement::Active, Placement::Backlog, &tok_b)?;
    assert_eq!(moved["placement"], "backlog");
    assert_eq!(
        ids_in(&core.state.store.lock(), Placement::Active),
        vec![a.clone(), w1.clone(), w2.clone(), c.clone(), d.clone()]
    );
    let restored = undo(&core, &b, &tok_b)?;
    assert_eq!(restored["placement"], "active");
    assert_eq!(ids_in(&core.state.store.lock(), Placement::Active), initial);
    assert!(
        events
            .0
            .lock()
            .iter()
            .any(|e| e["kind"] == "thread" && e["threadId"] == b),
        "place and undo emit thread events"
    );

    // Batch retire A, W1, C and undo LIFO restores exact original order + warp membership.
    let (tok_a, tok_w1, tok_c) = (new_id(), new_id(), new_id());
    place(&core, &a, Placement::Active, Placement::Retired, &tok_a)?;
    place(&core, &w1, Placement::Active, Placement::Retired, &tok_w1)?;
    place(&core, &c, Placement::Active, Placement::Retired, &tok_c)?;
    undo(&core, &c, &tok_c)?;
    undo(&core, &w1, &tok_w1)?;
    undo(&core, &a, &tok_a)?;
    {
        let store = core.state.store.lock();
        assert_eq!(ids_in(&store, Placement::Active), initial);
        assert_eq!(store.thread(&w1)?.warp.as_deref(), Some(warp.id.as_str()));
    }

    // Out-of-order individual undo of two consecutive moves restores both to original positions.
    let (tok_a2, tok_b2) = (new_id(), new_id());
    place(&core, &a, Placement::Active, Placement::Retired, &tok_a2)?;
    place(&core, &b, Placement::Active, Placement::Retired, &tok_b2)?;
    undo(&core, &a, &tok_a2)?;
    undo(&core, &b, &tok_b2)?;
    assert_eq!(ids_in(&core.state.store.lock(), Placement::Active), initial);

    // If a warp is dragged while a member is in Backlog, undo places the member inside the warp
    // at its new location rather than yanking the warp back.
    let tok_w1_drag = new_id();
    place(
        &core,
        &w1,
        Placement::Active,
        Placement::Backlog,
        &tok_w1_drag,
    )?;
    core.state
        .store
        .lock()
        .reorder_warp(&warp.id, Placement::Active, None)?;
    undo(&core, &w1, &tok_w1_drag)?;
    assert_eq!(
        ids_in(&core.state.store.lock(), Placement::Active),
        vec![
            a.clone(),
            b.clone(),
            c.clone(),
            d.clone(),
            w1.clone(),
            w2.clone()
        ]
    );

    // If a warp is dissolved while a member is retired, undo must not resurrect the dissolved warp.
    let tok_w1_dissolve = new_id();
    place(
        &core,
        &w1,
        Placement::Active,
        Placement::Retired,
        &tok_w1_dissolve,
    )?;
    core.state.store.lock().delete_warp(&warp.id)?;
    undo(&core, &w1, &tok_w1_dissolve)?;
    assert_eq!(core.state.store.lock().thread(&w1)?.warp, None);
    Ok(())
}

#[tokio::test]
async fn adjacent_middle_moves_restore_in_either_order() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let ids = ["A", "B", "C", "D", "E"].map(|name| create_used(&mut store, root.path(), name));
    let (core, _) = make_core(root.path(), store);
    for target in [Placement::Backlog, Placement::Retired] {
        for order in [[1, 2, 3], [3, 2, 1], [2, 3, 1]] {
            for restore in [[1, 2, 3], [3, 2, 1], [1, 3, 2], [2, 1, 3]] {
                let tokens = ids.each_ref().map(|_| new_id());
                for i in order {
                    place(&core, &ids[i], Placement::Active, target, &tokens[i])?;
                }
                for i in restore {
                    undo(&core, &ids[i], &tokens[i])?;
                }
                assert_eq!(
                    ids_in(&core.state.store.lock(), Placement::Active),
                    ids,
                    "{order:?} then {restore:?}"
                );
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn permanent_departures_close_their_slots_before_later_restores() -> Result<()> {
    for target in [Placement::Backlog, Placement::Retired] {
        for expire in [true, false] {
            let root = tempfile::tempdir()?;
            let mut store = locked_store(root.path())?;
            let ids =
                ["A", "B", "C", "D", "E"].map(|name| create_used(&mut store, root.path(), name));
            let (core, _) = make_core(root.path(), store);
            let tokens = ids.each_ref().map(|_| new_id());
            for i in 1..=3 {
                place(&core, &ids[i], Placement::Active, target, &tokens[i])?;
            }
            if expire {
                expire_token(&core.state.store.lock(), &tokens[1]);
                assert_eq!(finalize_due(&core)?, 1);
            } else {
                let other = if target == Placement::Backlog {
                    Placement::Retired
                } else {
                    Placement::Backlog
                };
                core.state
                    .store
                    .lock()
                    .patch(json!({"id":ids[1],"placement":other}))?;
            }
            for i in [2, 3] {
                undo(&core, &ids[i], &tokens[i])?;
            }
            assert_eq!(
                ids_in(&core.state.store.lock(), Placement::Active),
                [0, 2, 3, 4].map(|i| ids[i].clone())
            );
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Restore {
    Undo,
    SetPlacement,
}

impl Restore {
    async fn apply(self, core: &Core, id: &str, token: &str) -> Result<()> {
        use crate::action::{Action, Actor, dispatch};
        match self {
            Self::Undo => {
                undo(core, id, token)?;
            }
            Self::SetPlacement => {
                dispatch(
                    core,
                    Actor::User,
                    Action::SetPlacement {
                        id: id.to_owned(),
                        placement: Placement::Active,
                    },
                )
                .await?;
                assert!(undo(core, id, token).is_err());
                crate::sleep::check_due(core);
            }
        }
        Ok(())
    }
}

#[tokio::test]
async fn delete_during_undo_settles_requests_in_both_directions() -> Result<()> {
    use crate::action::{Action, Actor, dispatch};
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let caller = create_used(&mut store, root.path(), "Caller");
    let id = create_used(&mut store, root.path(), "Deleting");
    let recipient = create_used(&mut store, root.path(), "Recipient");
    store.pause_queue(&caller)?;
    store.pause_queue(&recipient)?;
    let mut enqueue = |from: &str, to: &str| {
        store.enqueue_request(
            to,
            "Work".into(),
            vec![],
            vec![],
            Caller::Thread {
                thread: from.into(),
            },
            None,
        )
    };
    let (incoming, _) = enqueue(&caller, &id)?;
    enqueue(&id, &recipient)?;
    let (core, _) = make_core(root.path(), store);
    let token = new_id();
    place(&core, &id, Placement::Active, Placement::Retired, &token)?;
    dispatch(&core, Actor::User, Action::DeleteThread { id: id.clone() }).await?;
    assert!(undo(&core, &id, &token).is_err());
    {
        let mut store = core.state.store.lock();
        assert!(store.deleted(&id)?);
        assert!(!store.has_pending_placement_undo(&id)?);
        assert!(store.requests(&recipient, RequestState::Queued)?.is_empty());
        store.patch(json!({"id":recipient,"placement":"retired"}))?;
    }
    finalize_due(&core)?;
    let mut store = core.state.store.lock();
    let events = store.take_peers(&caller, None)?.0;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].request_id.as_deref(), Some(incoming.id.as_str()));
    assert_eq!(events[0].kind, PeerKind::Failure);
    Ok(())
}

#[tokio::test]
async fn deleting_a_waiting_worker_notifies_its_caller_once_with_or_without_undo() -> Result<()> {
    use crate::action::{Action, Actor, dispatch};
    // Delete and Undo serialize under the store lock. Exercise both orders,
    // and compare them with an ordinary retirement that already settled.
    for restore_first in [Some(false), Some(true), None] {
        let root = tempfile::tempdir()?;
        let mut store = locked_store(root.path())?;
        let w = create_waiting_question_thread(&mut store, root.path());
        store.pause_queue(&w.caller)?;
        let (core, _) = make_core(root.path(), store);
        let token = new_id();
        if let Some(restore) = restore_first {
            place(&core, &w.id, Placement::Active, Placement::Retired, &token)?;
            if restore {
                undo(&core, &w.id, &token)?;
                assert!(core.state.store.lock().pending_question(&w.id)?.is_some());
            }
        } else {
            dispatch(
                &core,
                Actor::User,
                Action::SetPlacement {
                    id: w.id.clone(),
                    placement: Placement::Retired,
                },
            )
            .await?;
        }
        dispatch(
            &core,
            Actor::User,
            Action::DeleteThread { id: w.id.clone() },
        )
        .await?;
        assert!(undo(&core, &w.id, &token).is_err());
        assert!(!core.state.store.lock().has_deferred_retirement(&w.id)?);
        assert_eq!(finalize_due(&core)?, 0);
        let events = core.state.store.lock().take_peers(&w.caller, None)?.0;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].request_id.as_deref(), Some(w.request.as_str()));
        assert_eq!(events[0].kind, PeerKind::Failure);
    }
    Ok(())
}

#[tokio::test]
async fn a_stale_deferral_cannot_reopen_a_deleted_caller_for_delivery() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let caller = create_used(&mut store, root.path(), "Caller");
    let worker = create_used(&mut store, root.path(), "Worker");
    store.enqueue_request(
        &worker,
        "Work".into(),
        vec![],
        vec![],
        Caller::Thread {
            thread: caller.clone(),
        },
        None,
    )?;
    let (core, _) = make_core(root.path(), store);
    place(
        &core,
        &caller,
        Placement::Active,
        Placement::Retired,
        &new_id(),
    )?;
    let mut store = core.state.store.lock();
    // A tombstone from an earlier owner, before purge or the next expiry pass.
    store.mark_deleted(&caller)?;
    assert!(store.has_deferred_retirement(&caller)?);
    store.patch(json!({"id":worker,"placement":"retired"}))?;
    assert!(store.requests(&worker, RequestState::Queued)?.is_empty());
    assert!(!store.has_pending_peers(&caller)?);
    Ok(())
}

#[tokio::test]
async fn delete_during_undo_rolls_back_with_the_tombstone_and_survives_immediate_purge()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    use crate::action::{Action, Actor, dispatch};
    let w = create_waiting_question_thread(&mut store, root.path());
    store.pause_queue(&w.caller)?;
    let (core, _) = make_core(root.path(), store);
    let token = new_id();
    place(&core, &w.id, Placement::Active, Placement::Retired, &token)?;
    core.state.store.lock().conn.execute_batch(
        "CREATE TEMP TRIGGER fail_tombstone BEFORE UPDATE OF body ON threads
         WHEN json_extract(NEW.body,'$.deleted')=1 BEGIN SELECT RAISE(ABORT, 'before tombstone'); END;",
    )?;
    let error = dispatch(
        &core,
        Actor::User,
        Action::DeleteThread { id: w.id.clone() },
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("before tombstone"), "{error:#}");
    {
        let mut store = core.state.store.lock();
        assert!(store.has_deferred_retirement(&w.id)?);
        assert_eq!(store.requests(&w.id, RequestState::Active)?.len(), 1);
        assert!(!store.thread(&w.id)?.stopped_by_user);
        assert_eq!(store.pending_question(&w.id)?.unwrap().id, w.question);
        assert!(store.take_peers(&w.caller, None)?.0.is_empty());
    }
    let mut store = reopen_with(core, || locked_store(root.path())).await?;
    store.delete_thread(&w.id)?;
    assert!(!store.has_pending_placement_undo(&w.id)?);
    assert!(store.pending_question(&w.id)?.is_none());
    assert!(store.requests(&w.id, RequestState::Active)?.is_empty());
    let (core, _) = make_core(root.path(), store);
    assert!(crate::purge::purge(&core, &w.id, usize::MAX)?);
    assert!(undo(&core, &w.id, &token).is_err());
    assert_eq!(finalize_due(&core)?, 0);
    let events = core.state.store.lock().take_peers(&w.caller, None)?.0;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].request_id.as_deref(), Some(w.request.as_str()));
    assert_eq!(events[0].kind, PeerKind::Failure);
    Ok(())
}

#[tokio::test]
async fn deleting_a_retired_child_preserves_the_parents_undo() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let parent = create_used(&mut store, root.path(), "Parent");
    let child = create_waiting_question_thread(&mut store, root.path());
    let warp = store.create_warp("Family")?;
    store.assign_warp(&parent, Some(&warp.id))?;
    store.assign_warp(&child.id, Some(&warp.id))?;
    let mut member = store.delegate(&child.id, &parent)?;
    member.delegation = Some(Delegation::Finished);
    store.save_thread(&member)?;
    let (core, _) = make_core(root.path(), store);
    let token = new_id();
    place(
        &core,
        &parent,
        Placement::Active,
        Placement::Retired,
        &token,
    )?;
    {
        let mut store = core.state.store.lock();
        store.delete_thread(&child.id)?;
        assert!(!store.has_deferred_retirement(&child.id)?);
        assert!(store.has_deferred_retirement(&parent)?);
    }
    undo(&core, &parent, &token)?;
    let mut store = core.state.store.lock();
    assert_eq!(store.thread(&parent)?.placement, Placement::Active);
    assert!(store.deleted(&child.id)?);
    let events = store.take_peers(&child.caller, None)?.0;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, PeerKind::Failure);
    Ok(())
}

#[tokio::test]
async fn deleted_child_releases_its_slot_for_later_undos() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let [parent, child, b, c, end] = ["Parent", "Child", "B", "C", "End"]
        .map(|title| create_used(&mut store, root.path(), title));
    let warp = store.create_warp("Family")?;
    store.assign_warp(&parent, Some(&warp.id))?;
    store.assign_warp(&child, Some(&warp.id))?;
    let mut member = store.delegate(&child, &parent)?;
    member.delegation = Some(Delegation::Finished);
    store.save_thread(&member)?;
    store.arrange(Placement::Active)?;
    let (core, _) = make_core(root.path(), store);
    let moves = [&parent, &b, &c].map(|id| (id, new_id()));
    for (id, token) in &moves {
        place(&core, id, Placement::Active, Placement::Retired, token)?;
    }
    core.state.store.lock().delete_thread(&child)?;
    // When B returns, its right neighbour C is still missing. The original
    // family now takes one slot instead of two before B.
    for (id, token) in moves {
        undo(&core, id, &token)?;
    }
    assert_eq!(
        ids_in(&core.state.store.lock(), Placement::Active),
        [parent, b, c, end]
    );
    Ok(())
}

#[tokio::test]
async fn restored_caller_receives_failure_when_callee_expires_first() -> Result<()> {
    for restore in [Restore::Undo, Restore::SetPlacement] {
        for delegating in [true, false] {
            retained_failure_wakes_restored_caller(delegating, restore).await?;
        }
    }
    Ok(())
}

async fn retained_failure_wakes_restored_caller(delegating: bool, restore: Restore) -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (caller, callee, request) = {
        let mut store = core.state.store.lock();
        let caller = create_used(&mut store, root.path(), "Caller");
        let callee = create_used(&mut store, root.path(), "Callee");
        let (request, _) = store.enqueue_request(
            &callee,
            "Work".into(),
            vec![],
            vec![],
            Caller::Thread {
                thread: caller.clone(),
            },
            None,
        )?;
        let mut thread = store.thread(&caller)?;
        if delegating {
            let other = create_used(&mut store, root.path(), "Paused callee");
            store.enqueue_request(
                &other,
                "More work".into(),
                vec![],
                vec![],
                Caller::Thread {
                    thread: caller.clone(),
                },
                None,
            )?;
            store.pause_queue(&other)?;
            thread.status = Status::Delegating;
        } else {
            thread.persistent = Some(Persistence::new(1800));
            thread.sleep = Some(ThreadSleep {
                until: "2099-01-01T00:00:00Z".into(),
                reminder: String::new(),
                pending: false,
                tick: true,
                interval_secs: Some(1800),
                failures: 0,
            });
        }
        store.save_thread(&thread)?;
        (caller, callee, request)
    };
    let (a, b) = (new_id(), new_id());
    place(&core, &callee, Placement::Active, Placement::Retired, &b)?;
    place(&core, &caller, Placement::Active, Placement::Retired, &a)?;
    expire_token(&core.state.store.lock(), &b);
    assert_eq!(finalize_due(&core)?, 1);
    {
        let store = core.state.store.lock();
        assert!(store.has_pending_peers(&caller)?);
        assert!(!store.input_available(&caller)?);
        let failed: i64 = store.conn.query_row("SELECT count(*) FROM peer_inbox WHERE recipient=?1 AND json_extract(body,'$.requestId')=?2 AND json_extract(body,'$.kind')='failure'", [&caller, &request.id], |row| row.get(0))?;
        assert_eq!(failed, 1);
    }
    let core = reopen_with(core, || core_with_model(root.path(), &model.url)).await?;
    crate::sleep::start_held(&core)?;
    assert_eq!(core.state.agent.admissions(&caller), 0);
    restore.apply(&core, &caller, &a).await?;
    until("delivery of the retained failure", || {
        Ok(requests.load(std::sync::atomic::Ordering::SeqCst) == 1)
    })
    .await?;
    assert_eq!(core.state.agent.admissions(&caller), 1);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn restoration_after_restart_resumes_unpaused_queued_input_only() -> Result<()> {
    for restore in [Restore::Undo, Restore::SetPlacement] {
        resume_unpaused_queued_input(restore).await?;
    }
    Ok(())
}

async fn resume_unpaused_queued_input(restore: Restore) -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let ids = ["Paused", "Ready"]
        .map(|title| create_used(&mut core.state.store.lock(), root.path(), title));
    let tokens = [new_id(), new_id()];
    for (id, token) in ids.iter().zip(&tokens) {
        core.state.store.lock().enqueue_request(
            id,
            "Work".into(),
            vec![],
            vec![],
            Caller::User,
            None,
        )?;
        if id == &ids[0] {
            core.state.store.lock().pause_queue(id)?;
        }
        place(&core, id, Placement::Active, Placement::Retired, token)?;
    }
    let core = reopen_with(core, || core_with_model(root.path(), &model.url)).await?;
    crate::sleep::start_held(&core)?;
    for (id, token) in ids.iter().zip(&tokens) {
        assert_eq!(core.state.agent.admissions(id), 0);
        restore.apply(&core, id, token).await?;
    }
    until("delivery of the unpaused message", || {
        Ok(requests.load(std::sync::atomic::Ordering::SeqCst) == 1)
    })
    .await?;
    assert_eq!(core.state.agent.admissions(&ids[0]), 0);
    assert_eq!(core.state.agent.admissions(&ids[1]), 1);
    assert_eq!(core.state.store.lock().queued(Some(&ids[0]))?.len(), 1);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn ordinary_restore_after_restart_resumes_the_callers_held_delivery() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (caller, callee) = {
        let mut store = core.state.store.lock();
        let caller = create_used(&mut store, root.path(), "Caller");
        let callee = create_used(&mut store, root.path(), "Recipient");
        store.enqueue_request(
            &callee,
            "Work".into(),
            vec![],
            vec![],
            Caller::Thread {
                thread: caller.clone(),
            },
            None,
        )?;
        (caller, callee)
    };
    let token = new_id();
    place(
        &core,
        &caller,
        Placement::Active,
        Placement::Retired,
        &token,
    )?;
    let core = reopen_with(core, || core_with_model(root.path(), &model.url)).await?;
    crate::sleep::start_held(&core)?;
    assert_eq!(core.state.agent.admissions(&callee), 0);
    Restore::SetPlacement.apply(&core, &caller, &token).await?;
    until("ordinary restore releases the queued request", || {
        Ok(requests.load(std::sync::atomic::Ordering::SeqCst) == 1)
    })
    .await?;
    assert_eq!(core.state.agent.admissions(&callee), 1);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn reopening_just_the_parent_settles_its_retired_child_once_after_restart() -> Result<()> {
    for via_message in [true, false] {
        let root = tempfile::tempdir()?;
        let mut store = locked_store(root.path())?;
        let parent = create_used(&mut store, root.path(), "Parent");
        let child = create_waiting_question_thread(&mut store, root.path());
        let warp = store.create_warp("Family")?;
        store.assign_warp(&parent, Some(&warp.id))?;
        store.assign_warp(&child.id, Some(&warp.id))?;
        let mut member = store.delegate(&child.id, &parent)?;
        member.delegation = Some(Delegation::Finished);
        store.save_thread(&member)?;
        let (core, _) = make_core(root.path(), store);
        let token = new_id();
        place(
            &core,
            &parent,
            Placement::Active,
            Placement::Retired,
            &token,
        )?;
        if via_message {
            core.state.store.lock().reopen_retired(&parent)?;
        } else {
            core.state
                .store
                .lock()
                .patch(json!({"id":parent,"placement":"backlog"}))?;
        }
        assert!(undo(&core, &parent, &token).is_err());
        assert!(!pre_undo_owner_accepts(root.path())?);
        let reopened = reopen_with(core, || locked_store(root.path())).await?;
        let (core, _) = make_core(root.path(), reopened);
        assert!(!pre_undo_owner_accepts(root.path())?);
        finalize_due(&core)?;
        assert!(pre_undo_owner_accepts(root.path())?);
        finalize_due(&core)?;
        let mut store = core.state.store.lock();
        assert_ne!(store.thread(&parent)?.placement, Placement::Retired);
        assert_eq!(store.thread(&child.id)?.placement, Placement::Retired);
        assert!(!store.has_deferred_retirement(&child.id)?);
        assert!(store.pending_question(&child.id)?.is_none());
        assert!(store.requests(&child.id, RequestState::Active)?.is_empty());
        let replies = store
            .take_peers(&child.caller, None)?
            .0
            .into_iter()
            .filter(|e| e.request_id.as_deref() == Some(&child.request))
            .map(|e| e.kind)
            .collect::<Vec<_>>();
        assert_eq!(replies, [PeerKind::Failure]);
    }
    Ok(())
}

#[tokio::test]
async fn undo_respects_explicit_timer_cancellation_while_retired() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let id = create_used(&mut store, root.path(), "Timers");
    let (core, _) = make_core(root.path(), store);
    for tick in [true, false] {
        let mut t = core.state.store.lock().thread(&id)?;
        t.sleep = Some(ThreadSleep {
            until: "2099-01-01T00:00:00Z".into(),
            reminder: "Wake".into(),
            pending: false,
            tick,
            interval_secs: tick.then_some(1800),
            failures: 0,
        });
        t.persistent = tick.then(|| Persistence::new(1800));
        t.reminder = Some(ThreadReminder {
            until: "2099-01-02T00:00:00Z".into(),
            text: "Reminder".into(),
            failures: 0,
        });
        core.state.store.lock().save_thread(&t)?;
        let token = new_id();
        place(&core, &id, Placement::Active, Placement::Retired, &token)?;
        if tick {
            core.state.store.lock().set_persistent(&id, None)?;
        } else {
            core.state.store.lock().wake_thread(&id)?;
        }
        undo(&core, &id, &token)?;
        let restored = core.state.store.lock().thread(&id)?;
        assert!(restored.persistent.is_none());
        assert!(restored.sleep.is_none());
        assert!(restored.reminder.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn deferred_retirement_keeps_worktree_until_expiry() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let id = create_used(&mut store, root.path(), "Sleeping");
    let mut t = store.thread(&id)?;
    t.sleep = Some(ThreadSleep {
        until: "2099-01-01T00:00:00Z".into(),
        reminder: "Wake".into(),
        pending: false,
        tick: false,
        interval_secs: None,
        failures: 0,
    });
    store.save_thread(&t)?;
    let (core, _) = make_core(root.path(), store);
    let busy = || -> Result<bool> {
        let store = core.state.store.lock();
        Ok(crate::worktree_cleanup::busy(&store, &store.thread(&id)?)?.is_some())
    };
    assert!(busy()?);
    let token = new_id();
    place(&core, &id, Placement::Active, Placement::Retired, &token)?;
    assert!(busy()?);
    expire_token(&core.state.store.lock(), &token);
    assert_eq!(finalize_due(&core)?, 1);
    assert!(!busy()?);
    Ok(())
}

#[tokio::test]
async fn non_placement_edits_and_revoked_grants_preserved_on_undo() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let id = create_used(&mut store, root.path(), "Original title");
    let warp_new = store.create_warp("NewWarp")?;
    let mut thread = store.thread(&id)?;
    let sleep = ThreadSleep {
        until: "2099-01-01T00:00:00Z".into(),
        reminder: "Wake me".into(),
        pending: false,
        tick: false,
        interval_secs: None,
        failures: 0,
    };
    let reminder = ThreadReminder {
        until: "2099-01-02T00:00:00Z".into(),
        text: "Dated reminder".into(),
        failures: 0,
    };
    let persistent = Persistence::new(1800);
    let nudge = Nudge {
        task: "Check PR".into(),
        due: Some("2099-01-03T00:00:00Z".into()),
        count: 1,
        request: None,
        failures: 0,
    };
    thread.sleep = Some(sleep.clone());
    thread.reminder = Some(reminder.clone());
    thread.persistent = Some(persistent.clone());
    thread.nudge = Some(nudge.clone());
    thread.allowed = vec![ApprovalRule::Edits, ApprovalRule::Shell];
    thread.draft = "Old draft".into();
    thread.hold = "Old hold".into();
    store.save_thread(&thread)?;

    let (core, _) = make_core(root.path(), store);
    let token = new_id();
    place(&core, &id, Placement::Active, Placement::Retired, &token)?;
    {
        let mut store = core.state.store.lock();
        let retired = store.thread(&id)?;
        assert_eq!(retired.placement, Placement::Retired);
        assert!(retired.sleep.is_none());
        assert!(retired.reminder.is_none());
        assert!(retired.persistent.is_none());
        assert!(retired.nudge.is_none());
        assert!(retired.allowed.is_empty());

        // Make non-placement edits, assign a new warp, and explicitly revoke one prior grant.
        store.patch(json!({
            "id": id,
            "title": "Renamed while retired",
            "draft": "Updated draft",
            "hold": "Updated hold",
            "instructions": "Keep these instructions"
        }))?;
        store.assign_warp(&id, Some(&warp_new.id))?;
        store.set_allowed(&id, ApprovalRule::Shell, false)?;
    }

    undo(&core, &id, &token)?;
    let store = core.state.store.lock();
    let restored = store.thread(&id)?;
    assert_eq!(restored.placement, Placement::Active);
    assert_eq!(restored.title, "Renamed while retired");
    assert_eq!(restored.draft, "Updated draft");
    assert_eq!(restored.hold, "Updated hold");
    assert_eq!(restored.instructions, "Keep these instructions");
    assert_eq!(restored.warp.as_deref(), Some(warp_new.id.as_str()));
    assert_eq!(restored.sleep, Some(sleep));
    assert_eq!(restored.reminder, Some(reminder));
    assert_eq!(restored.persistent, Some(persistent));
    assert_eq!(restored.nudge, Some(nudge));
    assert_eq!(
        restored.allowed,
        vec![ApprovalRule::Edits],
        "explicitly revoked grant must not be re-granted on undo"
    );
    Ok(())
}

#[tokio::test]
async fn empty_thread_protected_across_autoclose_restart_and_rechecked_on_expiry() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let e_undo = create_empty(&mut store, root.path(), "Empty undo");
    let e_used = create_empty(&mut store, root.path(), "Empty then edited");
    let e_expire = create_empty(&mut store, root.path(), "Empty expire");
    let (core, _) = make_core(root.path(), store);

    let (t_undo, t_used, t_expire) = (new_id(), new_id(), new_id());
    let backlog = create_empty(&mut core.state.store.lock(), root.path(), "Backlog");
    let t_backlog = new_id();
    place(
        &core,
        &backlog,
        Placement::Active,
        Placement::Backlog,
        &t_backlog,
    )?;
    assert!(
        core.state
            .store
            .lock()
            .delete_empty_thread(&backlog)?
            .is_none()
    );
    place(
        &core,
        &e_undo,
        Placement::Active,
        Placement::Retired,
        &t_undo,
    )?;
    place(
        &core,
        &e_used,
        Placement::Active,
        Placement::Retired,
        &t_used,
    )?;
    place(
        &core,
        &e_expire,
        Placement::Active,
        Placement::Retired,
        &t_expire,
    )?;

    {
        let mut store = core.state.store.lock();
        assert!(store.find_thread(&e_undo)?.is_some());
        assert!(
            store.delete_empty_thread(&e_undo)?.is_none(),
            "auto-close close_thread(ifUntitled) must not delete thread during undo window"
        );
        assert!(
            store.delete_empty_retired(&e_undo)?.is_none(),
            "delete_empty_retired must not delete thread during undo window"
        );
    }

    use crate::action::{Action, Actor, dispatch};
    let close = |if_untitled| Action::CloseThread {
        id: e_undo.clone(),
        if_untitled,
    };
    assert_eq!(
        dispatch(&core, Actor::User, close(true)).await?["kept"],
        true
    );
    assert!(
        dispatch(&core, Actor::User, close(false))
            .await
            .unwrap_err()
            .to_string()
            .contains("Undo")
    );

    // Simulate daemon crash & restart: Store::open startup empty-retired sweep must preserve all 3.
    let reopened = reopen_with(core, || locked_store(root.path())).await?;
    assert!(reopened.find_thread(&e_undo)?.is_some());
    assert!(reopened.find_thread(&e_used)?.is_some());
    assert!(reopened.find_thread(&e_expire)?.is_some());

    let (core, _) = make_core(root.path(), reopened);

    // Undo still works after restart.
    undo(&core, &e_undo, &t_undo)?;
    assert_eq!(
        core.state.store.lock().thread(&e_undo)?.placement,
        Placement::Active
    );

    // Add content to e_used before expiry so eligibility recheck preserves it.
    {
        let mut store = core.state.store.lock();
        store.patch(json!({"id": e_used, "draft": "actually keep this"}))?;
        expire_token(&store, &t_used);
        expire_token(&store, &t_expire);
        expire_token(&store, &t_backlog);
    }
    let reopened = reopen_with(core, || locked_store(root.path())).await?;
    let (core, events) = make_core(root.path(), reopened);

    assert!(
        undo(&core, &e_expire, &t_expire).is_err(),
        "expired undo token must be rejected even before sweep runs"
    );

    let finalized = finalize_due(&core)?;
    assert_eq!(finalized, 3);
    assert!(
        core.state
            .store
            .lock()
            .delete_empty_thread(&backlog)?
            .is_some()
    );

    let store = core.state.store.lock();
    assert_eq!(
        store.thread(&e_used)?.placement,
        Placement::Retired,
        "thread that gained content before expiry must not be deleted"
    );
    assert!(
        store.find_thread(&e_expire)?.is_none(),
        "unused retired thread must be deleted once undo window expires"
    );
    assert!(
        events
            .0
            .lock()
            .iter()
            .any(|e| e["kind"] == "threadDeleted" && e["threadId"] == e_expire),
        "deleting expired empty thread emits threadDeleted"
    );
    Ok(())
}

#[tokio::test]
async fn waiting_question_thread_suspended_across_restart_restored_on_undo_and_settled_on_expiry()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let w_undo = create_waiting_question_thread(&mut store, root.path());
    let w_expire = create_waiting_question_thread(&mut store, root.path());
    let (core, _) = make_core(root.path(), store);

    let (t_undo, t_expire) = (new_id(), new_id());
    place(
        &core,
        &w_undo.id,
        Placement::Active,
        Placement::Retired,
        &t_undo,
    )?;
    place(
        &core,
        &w_expire.id,
        Placement::Active,
        Placement::Retired,
        &t_expire,
    )?;

    {
        let mut store = core.state.store.lock();
        for w in [&w_undo, &w_expire] {
            let thread = store.thread(&w.id)?;
            assert_eq!(thread.placement, Placement::Retired);
            assert_eq!(thread.status, Status::Idle);
            assert!(
                store.pending_question(&w.id)?.is_some(),
                "question must stay suspended, not skipped immediately"
            );
            assert_eq!(
                store.requests(&w.id, RequestState::Active)?.len(),
                1,
                "active request must not settle during undo window"
            );
            assert!(
                store.take_peers(&w.caller, None)?.0.is_empty(),
                "caller must not hear failure during undo window"
            );
        }
    }

    // Restart + startup resume passes must NOT resume or disconnect either suspended thread.
    assert!(!pre_undo_owner_accepts(root.path())?);
    let reopened = reopen_with(core, || locked_store(root.path())).await?;
    assert!(!pre_undo_owner_accepts(root.path())?);
    let (core, events) = make_core(root.path(), reopened);
    crate::sleep::resume_persistent(&core)?;
    crate::sleep::resume_interrupted(&core)?;
    crate::sleep::deliver_pending_answers(&core)?;
    crate::sleep::start_held(&core)?;
    crate::sleep::check_due(&core);

    {
        let store = core.state.store.lock();
        for w in [&w_undo, &w_expire] {
            let thread = store.thread(&w.id)?;
            assert_eq!(thread.placement, Placement::Retired);
            assert_eq!(thread.status, Status::Idle);
            assert!(store.pending_question(&w.id)?.is_some());
            assert_eq!(store.requests(&w.id, RequestState::Active)?.len(), 1);
        }
    }

    // Undo restores waiting status without losing the question or caller request.
    undo(&core, &w_undo.id, &t_undo)?;
    assert!(!pre_undo_owner_accepts(root.path())?);
    {
        let mut store = core.state.store.lock();
        let thread = store.thread(&w_undo.id)?;
        assert_eq!(thread.placement, Placement::Active);
        assert_eq!(thread.status, Status::Waiting);
        assert_eq!(
            store.pending_question(&w_undo.id)?.unwrap().id,
            w_undo.question
        );
        assert_eq!(store.requests(&w_undo.id, RequestState::Active)?.len(), 1);
        assert!(store.take_peers(&w_undo.caller, None)?.0.is_empty());
    }

    // Expiry skips the pending question, pauses/stops the thread, and settles the caller request.
    expire_token(&core.state.store.lock(), &t_expire);
    core.state.store.lock().conn.execute_batch(
        "CREATE TEMP TRIGGER fail_settlement BEFORE UPDATE ON requests
         BEGIN SELECT RAISE(ABORT, 'simulated settlement fault'); END;",
    )?;
    let failure = finalize_due(&core).unwrap_err();
    assert!(format!("{failure:#}").contains("simulated settlement fault"));
    assert!(!pre_undo_owner_accepts(root.path())?);
    {
        let mut store = core.state.store.lock();
        assert!(store.has_deferred_retirement(&w_expire.id)?);
        assert!(store.pending_question(&w_expire.id)?.is_some());
        assert!(store.take_peers(&w_expire.caller, None)?.0.is_empty());
        store.conn.execute_batch("DROP TRIGGER fail_settlement")?;
    }
    assert_eq!(finalize_due(&core)?, 1);
    assert_eq!(finalize_due(&core)?, 0);
    assert!(pre_undo_owner_accepts(root.path())?);
    {
        let mut store = core.state.store.lock();
        let thread = store.thread(&w_expire.id)?;
        assert_eq!(thread.placement, Placement::Retired);
        assert!(thread.queue_paused && thread.stopped_by_user);
        assert!(store.pending_question(&w_expire.id)?.is_none());
        let q = store.question(&w_expire.id, &w_expire.question)?;
        assert_eq!(
            q.request.unwrap().skip_reason.as_deref(),
            Some(crate::questions::SKIPPED_BY_RETIREMENT)
        );
        assert!(
            store
                .requests(&w_expire.id, RequestState::Active)?
                .is_empty()
        );
        let caller_events: Vec<_> = store
            .take_peers(&w_expire.caller, None)?
            .0
            .into_iter()
            .filter(|e| e.request_id.as_deref() == Some(w_expire.request.as_str()))
            .map(|e| e.kind)
            .collect();
        assert_eq!(caller_events, vec![PeerKind::Failure]);
    }
    assert!(
        events.0.lock().iter().any(|e| {
            e["kind"] == "item"
                && e["item"]["id"] == w_expire.question
                && e["item"]["state"] == "resolved"
        }),
        "expiry emits resolved question item event"
    );
    Ok(())
}

#[tokio::test]
async fn guards_match_existing_permissions_and_protect_running_work() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;

    // Running thread: Backlog allowed (continues running), Retire refused.
    let running = create_used(&mut store, root.path(), "Running");
    let mut t = store.thread(&running)?;
    t.status = Status::Running;
    t.active_turn = true;
    store.save_thread(&t)?;

    // Approval-waiting thread: Retire refused.
    let approving = create_used(&mut store, root.path(), "Approval wait");
    let mut t = store.thread(&approving)?;
    t.status = Status::Waiting;
    t.active_turn = true;
    store.save_thread(&t)?;
    let approval_item = Item {
        id: new_id(),
        thread_id: approving.clone(),
        kind: ItemKind::Approval,
        text: "Run command?".into(),
        state: ItemState::Pending,
        request: None,
        tool: None,
        at: Some("2026-01-01T00:00:00Z".into()),
        done_at: None,
        attachments: Vec::new(),
        answer_to: None,
        message: None,
        from: None,
        interrupted_at: None,
        display: Default::default(),
        notification: false,
        answers: None,
        needs: Vec::new(),
        reply: false,
        reply_to: None,
        unacked: None,
        scheduled: false,
        to: None,
        peer: None,
        awaits_read: false,
        read_at: None,
    };
    store.event(&json!({"threadId": approving, "kind": "item", "item": approval_item}))?;

    // Sending-message thread: Retire refused.
    let sending = create_used(&mut store, root.path(), "Sending");
    let (msg, _) = store.enqueue_request(
        &sending,
        "In flight".into(),
        Vec::new(),
        Vec::new(),
        Caller::User,
        None,
    )?;
    store.claim_queued(&sending, Some(&msg.id))?;

    // Pinned delegate thread: both Backlog and Retire refused.
    let pinned = create_used(&mut store, root.path(), "Pinned");
    store.set_delegate(&pinned, true)?;

    // Replica owned by another host: refused.
    let replica = create_used(&mut store, root.path(), "Replica");
    let mut rep = store.thread(&replica)?;
    rep.host = "other-host".into();
    store.conn.execute(
        "UPDATE threads SET body=?2 WHERE id=?1",
        rusqlite::params![replica, serde_json::to_string(&rep)?],
    )?;

    // Delegating thread with unresolved child vs settling outgoing request.
    let del_blocked = create_used(&mut store, root.path(), "Delegating blocked");
    let child = create_used(&mut store, root.path(), "Working child");
    let warp = store.create_warp("Delegates")?;
    store.assign_warp(&del_blocked, Some(&warp.id))?;
    store.assign_warp(&child, Some(&warp.id))?;
    store.delegate(&child, &del_blocked)?;
    let mut t = store.thread(&del_blocked)?;
    t.status = Status::Delegating;
    store.save_thread(&t)?;

    let del_settling = create_used(&mut store, root.path(), "Delegating settling");
    let callee = create_used(&mut store, root.path(), "Idle callee");
    let (outgoing, _) = store.enqueue_request(
        &callee,
        "Queued peer work".into(),
        Vec::new(),
        Vec::new(),
        Caller::Thread {
            thread: del_settling.clone(),
        },
        None,
    )?;
    let mut t = store.thread(&del_settling)?;
    t.status = Status::Delegating;
    store.save_thread(&t)?;

    let (core, _) = make_core(root.path(), store);

    // Running thread moves to Backlog and back without disturbing running state.
    let tok_run = new_id();
    place(
        &core,
        &running,
        Placement::Active,
        Placement::Backlog,
        &tok_run,
    )?;
    {
        let store = core.state.store.lock();
        let row = store.thread(&running)?;
        assert_eq!(row.placement, Placement::Backlog);
        assert_eq!(row.status, Status::Running);
        assert!(row.active_turn);
    }
    assert!(
        place(
            &core,
            &running,
            Placement::Backlog,
            Placement::Retired,
            &new_id()
        )
        .is_err()
    );
    undo(&core, &running, &tok_run)?;
    assert_eq!(
        core.state.store.lock().thread(&running)?.status,
        Status::Running
    );

    // Approval wait, sending, pinned, replica, unresolved delegating, bad target, bad token refused.
    assert!(
        place(
            &core,
            &approving,
            Placement::Active,
            Placement::Retired,
            &new_id()
        )
        .is_err()
    );
    assert!(
        place(
            &core,
            &sending,
            Placement::Active,
            Placement::Retired,
            &new_id()
        )
        .is_err()
    );
    assert!(
        place(
            &core,
            &pinned,
            Placement::Active,
            Placement::Backlog,
            &new_id()
        )
        .is_err()
    );
    assert!(
        place(
            &core,
            &pinned,
            Placement::Active,
            Placement::Retired,
            &new_id()
        )
        .is_err()
    );
    assert!(
        place(
            &core,
            &replica,
            Placement::Active,
            Placement::Backlog,
            &new_id()
        )
        .is_err()
    );
    assert!(
        place(
            &core,
            &del_blocked,
            Placement::Active,
            Placement::Retired,
            &new_id()
        )
        .is_err()
    );
    assert!(
        place(
            &core,
            &child,
            Placement::Active,
            Placement::Backlog,
            &new_id()
        )
        .is_err()
    );
    assert!(
        place(
            &core,
            &callee,
            Placement::Backlog,
            Placement::Active,
            &new_id()
        )
        .is_err()
    );
    assert!(
        place(
            &core,
            &callee,
            Placement::Active,
            Placement::Backlog,
            "not-a-uuid"
        )
        .is_err()
    );

    // Settling delegating thread retires reversibly, restores Delegating on undo, cancels on expiry.
    let tok_del = new_id();
    place(
        &core,
        &del_settling,
        Placement::Active,
        Placement::Retired,
        &tok_del,
    )?;
    {
        let mut store = core.state.store.lock();
        assert_eq!(store.thread(&del_settling)?.status, Status::Idle);
        assert!(store.claim_queued(&callee, None)?.is_none());
        assert!(store.claim_queued(&callee, Some(&outgoing.id))?.is_none());
        store.pause_queue(&callee)?;
        assert_eq!(
            store.requests(&callee, RequestState::Queued)?.len(),
            1,
            "outgoing queued request stays intact during undo window"
        );
    }
    undo(&core, &del_settling, &tok_del)?;
    assert_eq!(
        core.state.store.lock().thread(&del_settling)?.status,
        Status::Delegating
    );

    let tok_del2 = new_id();
    place(
        &core,
        &del_settling,
        Placement::Active,
        Placement::Retired,
        &tok_del2,
    )?;
    expire_token(&core.state.store.lock(), &tok_del2);
    finalize_due(&core)?;
    assert!(
        core.state
            .store
            .lock()
            .requests(&callee, RequestState::Queued)?
            .is_empty(),
        "expiry cancels deferred outgoing queued request"
    );
    Ok(())
}

#[tokio::test]
async fn repeated_retire_keeps_watches_until_the_decision_is_final() -> Result<()> {
    use crate::action::{Action, Actor, dispatch};
    use crate::delegation::WatchScope;

    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let id = create_used(&mut store, root.path(), "Watcher");
    let target = create_used(&mut store, root.path(), "Target");
    store.subscribe(&id, WatchScope::Thread, Some(&target))?;
    let (core, _) = make_core(root.path(), store);
    for restore in [true, false] {
        let token = new_id();
        place(&core, &id, Placement::Active, Placement::Retired, &token)?;
        dispatch(
            &core,
            Actor::User,
            Action::SetPlacement {
                id: id.clone(),
                placement: Placement::Retired,
            },
        )
        .await?;
        assert_eq!(core.state.store.lock().watches(&id)?.len(), 1);
        if restore {
            undo(&core, &id, &token)?;
            assert_eq!(core.state.store.lock().watches(&id)?[0].target, target);
        } else {
            expire_token(&core.state.store.lock(), &token);
            assert_eq!(finalize_due(&core)?, 1);
            assert!(core.state.store.lock().watches(&id)?.is_empty());
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_pre_undo_owner_can_supersede_a_backlog_move_and_return_to_backlog() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let id = create_used(&mut store, root.path(), "Moved twice");
    let other = create_used(&mut store, root.path(), "Renamed");
    let (core, _) = make_core(root.path(), store);
    let (stale, valid) = (new_id(), new_id());
    place(&core, &id, Placement::Active, Placement::Backlog, &stale)?;
    place(&core, &other, Placement::Active, Placement::Backlog, &valid)?;
    assert!(pre_undo_owner_accepts(root.path())?);
    let mut legacy = reopen_with(core, || locked_store(root.path())).await?;
    // The old owner writes the thread and its placement journal, but does
    // not know to invalidate the inverse. Bypass the new patch handler.
    let mut moved = legacy.thread(&id)?;
    for placement in [Placement::Active, Placement::Backlog] {
        moved.placement = placement;
        legacy.save_thread(&moved)?;
    }
    legacy.patch(json!({"id": other, "title": "New name"}))?;
    assert!(legacy.has_pending_placement_undo(&id)?);
    drop(legacy);
    let (core, _) = make_core(root.path(), locked_store(root.path())?);
    assert!(undo(&core, &id, &stale).is_err());
    assert_eq!(
        core.state.store.lock().thread(&id)?.placement,
        Placement::Backlog
    );
    undo(&core, &other, &valid)?;
    assert_eq!(core.state.store.lock().thread(&other)?.title, "New name");
    Ok(())
}

#[tokio::test]
async fn lifo_chain_idempotence_stale_moves_and_reorder_inside_retired() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let t = create_used(&mut store, root.path(), "Chain root");
    let other = create_used(&mut store, root.path(), "Other");
    let w = create_waiting_question_thread(&mut store, root.path());
    let retired_peer = create_used(&mut store, root.path(), "Retired peer");
    store.patch(json!({"id": retired_peer, "placement": "retired"}))?;
    let (core, _) = make_core(root.path(), store);

    // LIFO chain: Active -> Backlog (t1), then Backlog -> Retired (t2).
    let (t1, t2) = (new_id(), new_id());
    place(&core, &t, Placement::Active, Placement::Backlog, &t1)?;
    place(&core, &t, Placement::Backlog, Placement::Retired, &t2)?;

    // Idempotent repeat of place with same token & args; mismatched args error.
    let repeat = place(&core, &t, Placement::Backlog, Placement::Retired, &t2)?;
    assert_eq!(repeat["placement"], "retired");
    assert!(place(&core, &other, Placement::Active, Placement::Backlog, &t2).is_err());
    assert!(place(&core, &t, Placement::Active, Placement::Retired, &t2).is_err());

    // Out-of-order undo for same root refused; LIFO undo succeeds; repeat undo fails cleanly.
    assert!(undo(&core, &t, &t1).is_err());
    assert!(undo(&core, &other, &t2).is_err());
    let core = reopen_with(core, || {
        Ok(make_core(root.path(), locked_store(root.path())?).0)
    })
    .await?;
    undo(&core, &t, &t2)?;
    let core = reopen_with(core, || {
        Ok(make_core(root.path(), locked_store(root.path())?).0)
    })
    .await?;
    assert_eq!(
        core.state.store.lock().thread(&t)?.placement,
        Placement::Backlog
    );
    undo(&core, &t, &t1)?;
    assert_eq!(
        core.state.store.lock().thread(&t)?.placement,
        Placement::Active
    );
    assert!(undo(&core, &t, &t1).is_err());

    // Stale legacy manual placement move invalidates pending undo history.
    let t_stale = new_id();
    place(&core, &t, Placement::Active, Placement::Backlog, &t_stale)?;
    core.state
        .store
        .lock()
        .patch(json!({"id": t, "placement": "active"}))?;
    assert!(undo(&core, &t, &t_stale).is_err());
    assert_eq!(
        core.state.store.lock().thread(&t)?.placement,
        Placement::Active
    );

    // Reopening a retired thread invalidates deferred retirement so expiry does nothing destructive.
    let t_reopen = new_id();
    place(&core, &t, Placement::Active, Placement::Retired, &t_reopen)?;
    core.state.store.lock().reopen_retired(&t)?;
    assert!(undo(&core, &t, &t_reopen).is_err());
    assert_eq!(finalize_due(&core)?, 0);
    assert_eq!(
        core.state.store.lock().thread(&t)?.placement,
        Placement::Active
    );

    // Deleting a thread immediately removes its pending undo record.
    let t_del = new_id();
    place(&core, &other, Placement::Active, Placement::Retired, &t_del)?;
    core.state.store.lock().delete_thread(&other)?;
    assert!(undo(&core, &other, &t_del).is_err());
    assert_eq!(finalize_due(&core)?, 0);

    // Regression: reordering inside Retired must NOT drop the deferred retirement record or
    // suppress question/request settlement on expiry.
    let t_wait = new_id();
    place(&core, &w.id, Placement::Active, Placement::Retired, &t_wait)?;
    core.state.store.lock().reorder(&w.id, 0, None)?;
    expire_token(&core.state.store.lock(), &t_wait);
    assert_eq!(
        finalize_due(&core)?,
        1,
        "reordering inside Retired must preserve deferred retirement lifecycle record"
    );
    {
        let mut store = core.state.store.lock();
        assert!(store.pending_question(&w.id)?.is_none());
        assert!(store.requests(&w.id, RequestState::Active)?.is_empty());
        assert!(!store.take_peers(&w.caller, None)?.0.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn family_moves_and_finished_delegated_child_preserve_parent_on_undo() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let parent = create_used(&mut store, root.path(), "Parent");
    let working_child = create_used(&mut store, root.path(), "Working child");
    let finished_child = create_used(&mut store, root.path(), "Finished child");
    let warp = store.create_warp("Family")?;
    for member in [&parent, &working_child, &finished_child] {
        store.assign_warp(member, Some(&warp.id))?;
    }
    store.delegate(&working_child, &parent)?;
    store.delegate(&finished_child, &parent)?;
    let mut fc = store.thread(&finished_child)?;
    fc.delegation = Some(Delegation::ResultReady);
    fc.persistent = Some(Persistence::new(1800));
    store.save_thread(&fc)?;
    store.finish_delegation(&finished_child, Some(&parent))?;
    let finished_pos_before = store.thread(&finished_child)?.position;
    let (core, _) = make_core(root.path(), store);

    // Moving parent Active -> Backlog moves working child too, leaves finished child Retired;
    // undo restores both parent and working child cleanly.
    let tok_fam = new_id();
    place(
        &core,
        &parent,
        Placement::Active,
        Placement::Backlog,
        &tok_fam,
    )?;
    {
        let store = core.state.store.lock();
        assert_eq!(store.thread(&parent)?.placement, Placement::Backlog);
        assert_eq!(store.thread(&working_child)?.placement, Placement::Backlog);
        assert_eq!(store.thread(&finished_child)?.placement, Placement::Retired);
    }
    undo(&core, &parent, &tok_fam)?;
    {
        let store = core.state.store.lock();
        assert_eq!(store.thread(&parent)?.placement, Placement::Active);
        assert_eq!(store.thread(&working_child)?.placement, Placement::Active);
        assert_eq!(store.thread(&finished_child)?.placement, Placement::Retired);
    }

    // A child already in Retired was not part of this retirement.
    core.state.store.lock().make_independent(&working_child)?;
    let retire = new_id();
    place(
        &core,
        &parent,
        Placement::Active,
        Placement::Retired,
        &retire,
    )?;
    undo(&core, &parent, &retire)?;
    assert_eq!(
        core.state.store.lock().thread(&finished_child)?.persistent,
        fc.persistent
    );

    // Moving a retired finished delegated child to Backlog detaches parent/delegation without
    // losing parent on undo, and defers notifying the parent until expiry.
    let tok_fc = new_id();
    place(
        &core,
        &finished_child,
        Placement::Retired,
        Placement::Backlog,
        &tok_fc,
    )?;
    {
        let mut store = core.state.store.lock();
        let row = store.thread(&finished_child)?;
        assert_eq!(row.placement, Placement::Backlog);
        assert_eq!((row.parent, row.delegation), (None, None));
        assert!(
            store.take_peers(&parent, None)?.0.is_empty(),
            "parent must not be notified of detach until undo window expires"
        );
    }
    undo(&core, &finished_child, &tok_fc)?;
    {
        let store = core.state.store.lock();
        let row = store.thread(&finished_child)?;
        assert_eq!(row.placement, Placement::Retired);
        assert_eq!(row.parent.as_deref(), Some(parent.as_str()));
        assert_eq!(row.delegation, Some(Delegation::Finished));
        assert_eq!(row.position, finished_pos_before);
    }

    // Move finished child to Backlog again and let expiry run -> parent receives deferred notice.
    let tok_fc2 = new_id();
    place(
        &core,
        &finished_child,
        Placement::Retired,
        Placement::Backlog,
        &tok_fc2,
    )?;
    expire_token(&core.state.store.lock(), &tok_fc2);
    assert_eq!(finalize_due(&core)?, 1);
    {
        let mut store = core.state.store.lock();
        let row = store.thread(&finished_child)?;
        assert_eq!(row.placement, Placement::Backlog);
        assert_eq!((row.parent, row.delegation), (None, None));
        let peers = store.take_peers(&parent, None)?.0;
        assert_eq!(peers.len(), 1, "active parent hears once after expiry");
    }
    Ok(())
}

#[test]
fn placement_undos_table_stays_local_only() {
    assert!(crate::log::LOCAL.contains(&"placement_undos"));
    assert!(
        crate::log::TABLES
            .iter()
            .all(|table| table.name != "placement_undos"),
        "placement_undos must never replicate via log::TABLES"
    );
}

#[test]
fn reversible_retirement_keeps_rebased_positions_of_already_retired_children() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create_empty(&mut store, root.path(), "Parent");
    let retired = create_empty(&mut store, root.path(), "Retired child");
    let moving = create_empty(&mut store, root.path(), "Moving child");
    for id in [&retired, &moving] {
        let mut child = store.thread(id)?;
        child.parent = Some(parent.clone());
        child.delegation = Some(Delegation::Finished);
        if id == &retired {
            child.placement = Placement::Retired;
            child.position = i64::MAX - 1;
        }
        store.save_thread(&child)?;
    }
    store.patch_inner(json!({"id": parent, "placement": "retired"}), true)?;
    let gap = crate::warps::RETIRED_GAP;
    assert_eq!(store.thread(&retired)?.position, 0);
    assert_eq!(store.thread(&parent)?.position, gap);
    assert_eq!(store.thread(&moving)?.position, 2 * gap);
    Ok(())
}

#[tokio::test]
async fn a_wait_outlives_an_undo_window_on_either_side_and_ends_with_the_awaited_thread()
-> Result<()> {
    for undone in [false, true] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let awaited = create_used(&mut store, root.path(), "Awaited");
        let waiter = create_used(&mut store, root.path(), "Waiter");
        let worded = create_used(&mut store, root.path(), "Waits in words");
        store.set_waiting(&waiter, Some(awaited.clone()), None)?;
        store.set_waiting(&worded, None, Some("the signed contract".into()))?;
        let (core, events) = make_core(root.path(), store);
        let waiting = |id: &str| -> Result<Value> {
            Ok(serde_json::to_value(core.state.store.lock().thread(id)?)?["waitingFor"].clone())
        };
        let named = json!({"thread": awaited});

        // The waiters' own retirement, taken back.
        for (id, before) in [
            (&waiter, named.clone()),
            (&worded, json!({"text": "the signed contract"})),
        ] {
            let token = new_id();
            place(&core, id, Placement::Active, Placement::Retired, &token)?;
            assert_eq!(waiting(id)?, Value::Null);
            undo(&core, id, &token)?;
            assert_eq!(waiting(id)?, before);
        }

        // The awaited thread's retirement counts once it can't be undone.
        let token = new_id();
        place(
            &core,
            &awaited,
            Placement::Active,
            Placement::Retired,
            &token,
        )?;
        crate::sleep::check_due(&core);
        assert_eq!(waiting(&waiter)?, named);
        if undone {
            undo(&core, &awaited, &token)?;
            crate::sleep::check_due(&core);
            assert_eq!(waiting(&waiter)?, named);
            continue;
        }
        expire_token(&core.state.store.lock(), &token);
        crate::sleep::check_due(&core);
        assert_eq!(waiting(&waiter)?, Value::Null);
        assert!(events.0.lock().iter().any(|event| {
            event["kind"] == "thread"
                && event["threadId"] == waiter
                && event["thread"]["placement"] == "active"
                && event["thread"].get("waitingFor").is_none()
        }));
        let store = core.state.store.lock();
        assert!(store.queued(Some(&waiter))?.is_empty());
        assert_eq!(store.thread(&waiter)?.status, Status::Idle);
    }
    Ok(())
}

#[tokio::test]
async fn a_wait_here_outlives_the_undo_window_on_a_linked_computer() -> Result<()> {
    let (here, there) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let mut owner = Store::open(there.path())?;
    let awaited = create_used(&mut owner, there.path(), "Awaited");
    // Long idle, so only the retirement below can make it recent.
    let mut idle = owner.thread(&awaited)?;
    idle.last_used_at = "2020-01-01T00:00:00.000Z".into();
    owner.save_thread(&idle)?;
    let mut store = Store::open(here.path())?;
    let waiter = create_used(&mut store, here.path(), "Waiter");
    store.replica_put_thread(&idle)?;
    store.set_waiting(&waiter, Some(awaited.clone()), None)?;
    let (there, _) = make_core(there.path(), owner);
    let (here, _) = make_core(here.path(), store);
    assert_ne!(here.state.host, there.state.host);
    // The wait here once `row` arrived and the scheduler ran.
    let synced = |row: &crate::model::Thread| -> Result<Value> {
        here.state.store.lock().replica_put_thread(row)?;
        crate::sleep::check_due(&here);
        let waiter = here.state.store.lock().thread(&waiter)?;
        Ok(serde_json::to_value(waiter)?["waitingFor"].clone())
    };
    let row = || there.state.store.lock().thread(&awaited);
    let named = json!({"thread": awaited});

    let token = new_id();
    let retire = |token: &str| {
        place(
            &there,
            &awaited,
            Placement::Active,
            Placement::Retired,
            token,
        )
    };
    retire(&token)?;
    let retired = row()?;
    assert_eq!(retired.placement, Placement::Retired);
    assert_eq!(synced(&retired)?, named);
    undo(&there, &awaited, &token)?;
    assert_eq!(synced(&row()?)?, named);

    retire(&new_id())?;
    let mut retired = row()?;
    assert_eq!(synced(&retired)?, named);
    retired.last_used_at = "2020-01-01T00:00:00.000Z".into();
    assert_eq!(synced(&retired)?, Value::Null);
    Ok(())
}

/// A hidden thread whose row is gone, closed here or dropped as another
/// host's copy, still counts as hidden: a limited computer learns its ID
/// neither from a wait it left nor from one that Undo brings back.
#[tokio::test]
async fn a_removed_private_thread_stays_hidden_through_undo() -> Result<()> {
    use crate::{
        action::{Action, Actor},
        session::{CallPolicy, Frame, Request, handle, handle_in_with_policy},
    };
    let limited = CallPolicy {
        peer_supports_thread_flags: true,
        ..CallPolicy::default()
    };
    for copy in [false, true] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let mut hidden = create_empty(&mut store, root.path(), "Hidden");
        if copy {
            let mut row = store.thread(&hidden)?;
            row.id = new_id();
            row.host = "linked-computer".into();
            row.flags.insert("private".into());
            hidden = row.id.clone();
            store.replica_put_thread(&row)?;
        } else {
            store.set_flag(&hidden, "private", true)?;
        }
        let waiting = create_used(&mut store, root.path(), "Waiting");
        let undone = create_used(&mut store, root.path(), "Undone");
        for id in [&waiting, &undone] {
            store.set_waiting(id, Some(hidden.clone()), None)?;
        }
        let (core, events) = make_core(root.path(), store);
        let token = new_id();
        place(
            &core,
            &undone,
            Placement::Active,
            Placement::Retired,
            &token,
        )?;
        if copy {
            core.state.store.lock().replica_delete_thread(&hidden)?;
        } else {
            let action = Action::CloseThread {
                id: hidden.clone(),
                if_untitled: false,
            };
            handle(&core, Actor::User, Request::Act { action }).await?;
        }
        {
            let store = core.state.store.lock();
            assert!(store.find_thread(&hidden)?.is_none(), "copy {copy}");
            let left = store.thread(&waiting)?.waiting_for.unwrap_or_default();
            assert_eq!(left.thread.as_ref(), Some(&hidden), "copy {copy}");
            // As the next start reads it.
            store.reload_flagged_threads_cache()?;
        }
        let ask = |request| {
            let peer = Actor::Peer("remote-peer".into());
            handle_in_with_policy(&core, peer, request, None, limited.clone())
        };
        let snapshot = ask(Request::Snapshot).await?;
        let row = snapshot["threads"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|thread| thread["id"] == waiting)
            .expect("the waiting thread is sent");
        assert_eq!(row["waitingFor"], json!({}), "copy {copy}");
        events.0.lock().clear();
        let action = Action::UndoPlacement {
            id: undone.clone(),
            token,
            at: Some(chrono::Utc::now().timestamp_millis()),
        };
        let restored = ask(Request::Act { action }).await?;
        assert_eq!(restored["waitingFor"], json!({}), "copy {copy}");
        let mut filter = crate::link::serve::PeerFlagFilter::new(core.state.host.clone());
        let mut waits = 0;
        for payload in events.0.lock().iter() {
            waits += usize::from(payload["thread"]["waitingFor"]["thread"] == hidden);
            let line = serde_json::to_string(&Frame::Event {
                event: "river-pilot-event".into(),
                payload: payload.clone(),
                from: None,
            })?;
            let sent = filter.filter(line.into(), true, &limited.peer_supported_flags);
            assert!(!sent.unwrap_or_default().contains(&hidden), "copy {copy}");
        }
        assert!(waits > 0, "Undo announced the wait it brought back");
    }
    Ok(())
}

/// The copy of a thread whose computer is offline can name a removed private
/// thread, or its pull request, for any time. The statement that prunes
/// `flagged_deletions` at each start is the one earlier builds run too. It
/// takes the other rows, and leaves the mark of a removed thread however late.
#[tokio::test]
async fn the_mark_of_a_removed_private_thread_is_never_pruned() -> Result<()> {
    use crate::{action::Actor, model::WaitingFor, session};
    for names_pr in [false, true] {
        let root = tempfile::tempdir()?;
        {
            let mut store = Store::open(root.path())?;
            let kept = create_used(&mut store, root.path(), "Kept");
            let hidden = create_empty(&mut store, root.path(), "Hidden");
            let mut copy = store.thread(&kept)?;
            copy.id = new_id();
            copy.host = "offline-computer".into();
            copy.waiting_for = Some(WaitingFor {
                thread: (!names_pr).then(|| hidden.clone()),
                prs: names_pr.then_some(7302).into_iter().collect(),
                ..Default::default()
            });
            store.replica_put_thread(&copy)?;
            for id in [&hidden, &kept] {
                store.set_flag(id, "private", true)?;
            }
            store.set_flag(&kept, "private", false)?;
            let mut dropped = store.thread(&hidden)?;
            assert!(store.delete_empty_thread(&hidden)?.is_some());
            dropped.id = new_id();
            dropped.host = "linked-computer".into();
            for _ in 0..3 {
                store.replica_put_thread(&dropped)?;
                store.replica_delete_thread(&dropped.id)?;
            }
            let in_a_century = chrono::Utc::now().timestamp() + 100 * 365 * 86_400;
            store.conn.execute(
                "DELETE FROM flagged_deletions WHERE at < ?1",
                [in_a_century - 86_400],
            )?;
        }
        let store = Store::open(root.path())?;
        let (left, of_kept): (i64, i64) = store.conn.query_row(
            "SELECT count(*), count(id) FROM flagged_deletions LEFT JOIN threads ON id=thread_id",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let (core, _) = make_core(root.path(), store);
        let peer = Actor::Peer("remote-peer".into());
        let limited = session::CallPolicy::default();
        let request = session::Request::Snapshot;
        let snapshot = session::handle_in_with_policy(&core, peer, request, None, limited).await?;
        let mut rows = snapshot["threads"].as_array().into_iter().flatten();
        let copy = rows.find(|thread| thread["host"] == "offline-computer");
        let copy = copy.expect("the copy is sent");
        assert_eq!(copy["waitingFor"], json!({}), "names a PR: {names_pr}");
        // One for the closed thread; for the copy, one for each computer.
        assert_eq!((left, of_kept), (3, 0), "marks of removed threads only");
    }
    Ok(())
}

/// A removed thread's mark moves from the threads held to the threads
/// removed. A computer asking at that moment finds it in one or the other.
#[test]
fn a_private_thread_is_hidden_at_every_moment_of_its_removal() {
    use std::{
        collections::BTreeSet,
        sync::atomic::{AtomicBool, Ordering},
    };
    let (host, done) = (new_id(), AtomicBool::new(false));
    let private = BTreeSet::from(["private".to_owned()]);
    let hold = |held: bool| {
        let (flagged, removed) = if held {
            (
                vec![("thread".to_owned(), private.clone())],
                BTreeSet::new(),
            )
        } else {
            (Vec::new(), BTreeSet::from([private.clone()]))
        };
        crate::store::replace_host_flagged_threads(&host, flagged, removed);
    };
    hold(true);
    std::thread::scope(|scope| {
        let asked = scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                assert!(crate::store::hides_a_thread(&host, BTreeSet::is_empty));
            }
        });
        (0..100_000).for_each(|turn| hold(turn % 2 == 0));
        done.store(true, Ordering::Relaxed);
        asked.join().expect("always hidden");
    });
}
