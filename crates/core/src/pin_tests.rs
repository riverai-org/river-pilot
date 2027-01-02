use anyhow::Result;
use serde_json::{Value, json};

use crate::{
    action::{Action, Actor, dispatch},
    model::{Placement, Status},
    stop_all_tests::{core, create, running},
    store::Store,
};

const PINNED: &str = "remove its acts-for-me privilege";

fn assert_pinned<T: std::fmt::Debug>(result: Result<T>, what: &str) {
    let error = result.expect_err(what);
    assert!(format!("{error:#}").contains(PINNED), "{what}: {error:#}");
}

fn pinned_in_warp(store: &mut Store) -> Result<(String, String, String)> {
    let chief = create(store, "Chief of Staff")?;
    let staff = store.create_warp("Staff")?.id;
    let other = store.create_warp("Other")?.id;
    store.assign_warp(&chief, Some(&staff))?;
    store.set_delegate(&chief, true)?;
    Ok((chief, staff, other))
}

#[test]
fn a_thread_acting_for_the_user_is_pinned_until_it_loses_the_privilege() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (chief, staff, other) = pinned_in_warp(&mut store)?;

    assert_pinned(
        store.patch(json!({"id": chief, "placement": "backlog"})),
        "backlogging",
    );
    assert_pinned(
        store.patch(json!({"id": chief, "placement": "retired"})),
        "retiring",
    );
    assert_pinned(store.retire_after_reply(&chief), "retiring itself");
    assert_pinned(
        store.assign_warp(&chief, Some(&other)),
        "moving to another warp",
    );
    assert_pinned(store.assign_warp(&chief, None), "leaving its warp");
    assert_pinned(store.fork(&chief, None), "forking");
    let parent = create(&mut store, "Parent")?;
    store.assign_warp(&parent, Some(&staff))?;
    assert_pinned(
        store.delegate(&chief, &parent),
        "becoming a delegated child",
    );
    let thread = store.thread(&chief)?;
    assert_eq!(thread.placement, Placement::Active);
    assert_eq!(thread.warp.as_deref(), Some(staff.as_str()));
    assert!(!thread.retire_on_idle);

    store.patch(json!({"id": chief, "title": "Renamed", "instructions": "Be brief"}))?;
    store.reorder(&chief, 0, Some(&staff))?;

    store.set_delegate(&chief, false)?;
    store.fork(&chief, None)?;
    store.assign_warp(&chief, Some(&other))?;
    store.patch(json!({"id": chief, "placement": "backlog"}))?;
    store.patch(json!({"id": chief, "placement": "retired"}))?;
    Ok(())
}

#[test]
fn a_pinned_thread_joins_a_warp_and_returns_to_the_active_list() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let chief = create(&mut store, "Chief of Staff")?;
    store.set_delegate(&chief, true)?;
    let staff = store.create_warp("Staff")?.id;
    store.assign_warp(&chief, Some(&staff))?;
    assert_eq!(store.thread(&chief)?.warp.as_deref(), Some(staff.as_str()));

    let mut legacy = store.thread(&chief)?;
    legacy.placement = Placement::Backlog;
    store.save_thread(&legacy)?;
    store.patch(json!({"id": chief, "placement": "active"}))?;
    assert_eq!(store.thread(&chief)?.placement, Placement::Active);
    Ok(())
}

#[test]
fn a_thread_retired_with_the_privilege_before_pinning_can_still_be_edited() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let chief = create(&mut store, "Chief of Staff")?;
    let mut legacy = store.thread(&chief)?;
    legacy.placement = Placement::Retired;
    legacy.delegate = true;
    store.save_thread(&legacy)?;

    store.patch(json!({"id": chief, "title": "Old chief", "draft": "notes"}))?;
    store.set_delegate(&chief, false)?;
    assert!(!store.thread(&chief)?.delegate);
    Ok(())
}

#[test]
fn only_an_independent_active_thread_gets_the_privilege() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let shelved = create(&mut store, "Shelved")?;
    store.patch(json!({"id": shelved, "placement": "backlog"}))?;
    assert!(store.set_delegate(&shelved, true).is_err());
    let parent = create(&mut store, "Parent")?;
    let child = create(&mut store, "Child")?;
    let warp = store.create_warp("Work")?.id;
    store.assign_warp(&parent, Some(&warp))?;
    store.assign_warp(&child, Some(&warp))?;
    store.delegate(&child, &parent)?;
    assert!(store.set_delegate(&child, true).is_err());
    Ok(())
}

#[test]
fn dissolving_its_warp_waits_until_the_thread_loses_the_privilege() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (chief, staff, _) = pinned_in_warp(&mut store)?;
    assert_pinned(store.delete_warp(&staff), "dissolving its warp");
    assert_eq!(store.thread(&chief)?.warp.as_deref(), Some(staff.as_str()));
    store.set_delegate(&chief, false)?;
    store.delete_warp(&staff)?;
    assert_eq!(store.thread(&chief)?.warp, None);
    Ok(())
}

#[test]
fn a_child_given_the_privilege_before_pinning_stays_where_it_is() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let parent = create(&mut store, "Parent")?;
    let child = create(&mut store, "Child")?;
    let warp = store.create_warp("Work")?.id;
    store.assign_warp(&parent, Some(&warp))?;
    store.assign_warp(&child, Some(&warp))?;
    store.delegate(&child, &parent)?;
    let mut legacy = store.thread(&child)?;
    legacy.delegate = true;
    legacy.delegation = Some(crate::model::Delegation::ResultReady);
    store.save_thread(&legacy)?;

    assert_pinned(
        store.patch(json!({"id": parent, "placement": "backlog"})),
        "moving its parent's family",
    );
    assert_pinned(
        store.finish_delegation(&child, Some(&parent)),
        "finishing it, which retires it",
    );
    assert_eq!(store.thread(&child)?.placement, Placement::Active);
    assert_eq!(store.thread(&parent)?.placement, Placement::Active);

    store.set_delegate(&child, false)?;
    store.finish_delegation(&child, Some(&parent))?;
    assert_eq!(store.thread(&child)?.placement, Placement::Retired);
    Ok(())
}

#[test]
fn the_privilege_cancels_a_retirement_the_thread_asked_for() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let chief = create(&mut store, "Chief of Staff")?;
    running(&mut store, &chief)?;
    assert!(store.retire_after_reply(&chief)?.retire_on_idle);
    store.set_delegate(&chief, true)?;
    store.event(&json!({"kind":"status","threadId":chief,"status":"idle"}))?;
    let thread = store.thread(&chief)?;
    assert_eq!(thread.status, Status::Idle);
    assert_eq!(thread.placement, Placement::Active);
    Ok(())
}

#[tokio::test]
async fn every_path_refuses_to_move_a_pinned_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (chief, other, deputy) = {
        let mut store = Store::open(root.path())?;
        let (chief, _, other) = pinned_in_warp(&mut store)?;
        let deputy = create(&mut store, "Deputy")?;
        store.set_delegate(&deputy, true)?;
        (chief, other, deputy)
    };
    let core = core(root.path())?;
    let act = |action: Value| {
        crate::warps::execute(
            &core,
            &deputy,
            json!({"op": "act", "thread": chief, "action": action}),
        )
    };

    let ordinary = create(&mut core.state.store.lock(), "Ordinary")?;
    let warps = core.state.store.lock().warps()?.len();
    assert_pinned(
        dispatch(
            &core,
            Actor::User,
            Action::CreateWarp {
                name: "New".into(),
                color: None,
                threads: vec![ordinary.clone(), chief.clone()],
                budget_limit: None,
            },
        )
        .await,
        "the user making a warp of it and another thread",
    );
    assert_eq!(core.state.store.lock().warps()?.len(), warps);
    assert_eq!(core.state.store.lock().thread(&ordinary)?.warp, None);

    for placement in [Placement::Backlog, Placement::Retired] {
        assert_pinned(
            dispatch(
                &core,
                Actor::User,
                Action::SetPlacement {
                    id: chief.clone(),
                    placement,
                },
            )
            .await,
            "the user moving it",
        );
    }
    assert_pinned(
        dispatch(
            &core,
            Actor::User,
            Action::MoveThread {
                id: chief.clone(),
                position: 0,
                warp: Some(other.clone()),
                raise_only: false,
            },
        )
        .await,
        "the user dragging it into another warp",
    );
    assert_pinned(
        dispatch(
            &core,
            Actor::Agent(chief.clone()),
            Action::SetPlacement {
                id: chief.clone(),
                placement: Placement::Retired,
            },
        )
        .await,
        "retiring itself",
    );
    assert_pinned(
        act(json!({"action": "set_placement", "placement": "retired"})).await,
        "another thread retiring it",
    );
    assert_pinned(
        act(json!({"action": "set_placement", "placement": "backlog"})).await,
        "another thread backlogging it",
    );
    assert_pinned(
        act(json!({"action": "move_thread", "position": 0, "warp": other})).await,
        "another thread moving it",
    );
    assert_pinned(
        crate::fork::execute(&core, chief.clone(), None).await,
        "forking it",
    );
    assert_eq!(
        core.state.store.lock().thread(&chief)?.placement,
        Placement::Active
    );

    core.state
        .store
        .lock()
        .event(&json!({"kind":"status","threadId":chief,"status":"waiting","turn":true}))?;
    assert_pinned(
        dispatch(
            &core,
            Actor::User,
            Action::SetPlacement {
                id: chief.clone(),
                placement: Placement::Retired,
            },
        )
        .await,
        "the user retiring it while it waits on them",
    );
    let thread = core.state.store.lock().thread(&chief)?;
    assert_eq!(thread.status, Status::Waiting, "its wait goes on");
    assert!(!thread.queue_paused, "a refused retirement stops nothing");
    core.state
        .store
        .lock()
        .event(&json!({"kind":"status","threadId":chief,"status":"idle"}))?;

    dispatch(
        &core,
        Actor::User,
        Action::SetDelegate {
            id: chief.clone(),
            delegate: false,
        },
    )
    .await?;
    act(json!({"action": "move_thread", "position": 0, "warp": other})).await?;
    act(json!({"action": "set_placement", "placement": "backlog"})).await?;
    assert_eq!(
        core.state.store.lock().thread(&chief)?.placement,
        Placement::Backlog
    );
    Ok(())
}

#[tokio::test]
async fn a_warp_of_a_linked_hosts_pinned_thread_is_never_made() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (ordinary, replica) = {
        let mut store = Store::open(root.path())?;
        let ordinary = create(&mut store, "Ordinary")?;
        let (replica, _, _) = pinned_in_warp(&mut store)?;
        let mut thread = store.thread(&replica)?;
        thread.host = "linked-host".into();
        store.save_thread(&thread)?;
        store.reload_replica_owners()?;
        assert!(!store.owns(&store.thread(&replica)?));
        (ordinary, replica)
    };
    let core = core(root.path())?;
    let warps = core.state.store.lock().warps()?.len();
    let error = dispatch(
        &core,
        Actor::User,
        Action::CreateWarp {
            name: "New".into(),
            color: None,
            threads: vec![ordinary.clone(), replica.clone()],
            budget_limit: None,
        },
    )
    .await
    .expect_err("making a warp of a linked host's pinned thread");
    assert!(
        format!("{error:#}").contains("different hosts"),
        "{error:#}"
    );
    assert_eq!(core.state.store.lock().warps()?.len(), warps);
    assert_eq!(core.state.store.lock().thread(&ordinary)?.warp, None);
    Ok(())
}
