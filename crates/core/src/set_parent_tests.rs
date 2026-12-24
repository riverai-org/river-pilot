use anyhow::Result;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    delegation::{Caller, PeerKind, RequestState, WatchScope},
    model::{Delegation, Persistence, Placement, Status, Workspace},
    needs_human::DeclaredNeed,
    store::Store,
};

const PR: &str = "https://github.com/river-pilot/repo/pull/7";

fn thread(store: &mut Store, title: &str) -> Result<String> {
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

/// A captain and a thread started on its own in the captain's warp.
fn pair(store: &mut Store) -> Result<(String, String)> {
    let captain = thread(store, "Captain")?;
    let worker = thread(store, "Worker")?;
    let warp = store.create_warp("Project")?;
    store.assign_warp(&captain, Some(&warp.id))?;
    store.assign_warp(&worker, Some(&warp.id))?;
    Ok((captain, worker))
}

fn start(store: &mut Store, id: &str, caller: Caller) -> Result<String> {
    let (message, _) =
        store.enqueue_request(id, "Do it".into(), Vec::new(), Vec::new(), caller, None)?;
    store.claim_queued(id, Some(&message.id))?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":"Do it"}]}}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    Ok(message.id)
}

fn reply(store: &mut Store, id: &str, text: &str) -> Result<()> {
    let item = Uuid::new_v4().to_string();
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":item,"threadId":id,"kind":"assistant","state":"complete","text":text}}))?;
    store.event(
        &json!({"kind":"reply","threadId":id,"inputId":store.thread(id)?.request_id,"itemId":item}),
    )?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    Ok(())
}

fn decision(owner: &str) -> Result<DeclaredNeed> {
    Ok(serde_json::from_value(json!({
        "kind":"decision",
        "url":format!("thread:{owner}"),
        "title":"Ship it?",
        "question":"Ship it?",
        "blocked_on":"Choose",
    }))?)
}

fn pr(store: &Store) -> Result<Value> {
    Ok(crate::store::rows(&store.conn, "SELECT body FROM prs WHERE id=?1", [PR])?.remove(0))
}

/// What the move must leave alone on a thread.
fn kept(store: &Store, id: &str) -> Result<Value> {
    let thread = store.thread(id)?;
    Ok(json!({
        "status": thread.status,
        "placement": thread.placement,
        "warp": thread.warp,
        "persistent": thread.persistent,
        "sleep": thread.sleep,
        "reportsTo": thread.reports_to,
        "requests": store.requests(id, RequestState::Active)?.len(),
        "queued": store.queued(Some(id))?.len(),
        "needs": store.needs_human(Some(id))?.iter().filter(|need| need.thread_id == id).count(),
    }))
}

/// A standing thread with finished work, an open decision for the user, and
/// a PR, put under a captain: nothing about it changes but its parent, its
/// PR goes with it, it owes the captain nothing, and nobody hears of it.
/// Making it independent again puts everything back.
#[test]
fn an_idle_standing_thread_moves_under_a_parent_quietly_and_back() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (captain, worker) = pair(&mut store)?;
    let watcher = thread(&mut store, "Chief of Staff")?;
    store.subscribe(&watcher, WatchScope::All, None)?;
    for id in [&captain, &worker] {
        store.set_persistent(id, Some(Persistence::new(600)))?;
    }
    start(&mut store, &worker, Caller::User)?;
    reply(&mut store, &worker, "Done for now.")?;
    store.declare_needs(&worker, Some("notify"), &[decision(&worker)?])?;
    store.save_pr(
        &worker,
        json!({"id":PR,"url":PR,"number":7,"title":"Change","state":"OPEN","isDraft":false}),
    )?;
    store.take_peers(&watcher, None)?;
    let worker_before = kept(&store, &worker)?;
    let captain_before = kept(&store, &captain)?;
    let pr_before = pr(&store)?;
    let thread_before = serde_json::to_value(store.thread(&worker)?)?;

    let (moved, holders) = store.set_parent(&worker, &captain)?;
    assert_eq!(moved.parent.as_deref(), Some(captain.as_str()));
    assert_eq!(moved.delegation, Some(Delegation::ResultReady));
    assert!(!moved.awaiting_review());
    // As `warp acknowledge` leaves a child: nothing to review, no delivery.
    assert_eq!(moved.delivery, None);
    assert!(moved.acknowledged.is_some());
    assert!(store.pending_reviews(&captain)?.is_empty());
    assert_eq!(kept(&store, &worker)?, worker_before);
    assert_eq!(kept(&store, &captain)?, captain_before);
    for id in [&captain, &worker, &watcher] {
        assert!(!store.has_pending_peers(id)?, "{id} heard of the move");
    }
    // Its PR is held where a child's is, and it still finds it as its own.
    assert_eq!(pr(&store)?["threadId"], captain);
    assert_eq!(pr(&store)?["via"], worker);
    assert_eq!(store.attached_pr(&worker)?.as_deref(), Some(PR));
    assert_eq!(holders.len(), 2);
    // A standing child keeps ticking and may sleep.
    assert!(store.sleep_ready(&store.thread(&worker)?, true)?);

    store.make_independent(&worker)?;
    assert_eq!(serde_json::to_value(store.thread(&worker)?)?, thread_before);
    assert_eq!(pr(&store)?, pr_before);
    assert_eq!(kept(&store, &captain)?, captain_before);
    Ok(())
}

/// A thread answering the user when it is moved answers the user, not its
/// new parent; only that new result is the parent's to accept.
#[test]
fn a_running_thread_keeps_answering_the_user() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (captain, worker) = pair(&mut store)?;
    start(&mut store, &worker, Caller::User)?;

    let (moved, _) = store.set_parent(&worker, &captain)?;
    assert_eq!(moved.delegation, Some(Delegation::Working));
    assert_eq!(moved.status, Status::Running);
    reply(&mut store, &worker, "Here is what you asked for.")?;
    assert!(store.requests(&worker, RequestState::Active)?.is_empty());
    assert!(!store.has_pending_peers(&captain)?);
    assert!(store.thread(&worker)?.awaiting_review());
    Ok(())
}

/// The move adds no request: a thread a captain later asks for work
/// reports to it as a spawned child does.
#[test]
fn a_moved_thread_reports_later_work_to_its_caller() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (captain, worker) = pair(&mut store)?;
    store.set_parent(&worker, &captain)?;
    assert!(store.queued(Some(&worker))?.is_empty());
    start(
        &mut store,
        &worker,
        Caller::Thread {
            thread: captain.clone(),
        },
    )?;
    reply(&mut store, &worker, "Finished.")?;
    let (events, _) = store.take_peers(&captain, None)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, PeerKind::Result);
    store.finish_delegation(&worker, Some(&captain))?;
    assert_eq!(store.thread(&worker)?.placement, Placement::Retired);
    Ok(())
}

#[test]
fn a_move_is_refused_across_warps_sections_cycles_and_parents() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (captain, worker) = pair(&mut store)?;
    let outsider = thread(&mut store, "Elsewhere")?;
    assert!(store.set_parent(&outsider, &captain).is_err());
    store.patch(json!({"id":worker,"placement":"backlog"}))?;
    assert!(store.set_parent(&worker, &captain).is_err());
    assert_eq!(store.thread(&worker)?.parent, None);
    store.patch(json!({"id":worker,"placement":"active"}))?;
    store.set_parent(&worker, &captain)?;
    assert!(store.set_parent(&captain, &worker).is_err());
    let other = thread(&mut store, "Other")?;
    let warp = store.thread(&captain)?.warp;
    store.assign_warp(&other, warp.as_deref())?;
    assert!(store.set_parent(&worker, &other).is_err());
    assert_eq!(
        store.thread(&worker)?.parent.as_deref(),
        Some(captain.as_str())
    );
    Ok(())
}

/// A PR a deleted child attached is held by the thread it worked for and
/// keeps naming the child, whose settings guard it: that thread does not
/// move until the PR is detached.
#[test]
fn a_pr_whose_attacher_was_deleted_keeps_its_holder_in_place() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (captain, worker) = pair(&mut store)?;
    let helper = thread(&mut store, "Helper")?;
    let warp = store.thread(&worker)?.warp;
    store.assign_warp(&helper, warp.as_deref())?;
    store.delegate(&helper, &worker)?;
    store.save_pr(
        &helper,
        json!({"id":PR,"url":PR,"number":7,"title":"Change","state":"OPEN","isDraft":false}),
    )?;
    store.mark_deleted(&helper)?;
    assert_eq!(pr(&store)?["threadId"], worker);

    let error = store.set_parent(&worker, &captain).unwrap_err();
    assert!(format!("{error:#}").contains("detach"), "{error:#}");
    assert_eq!(store.thread(&worker)?.parent, None);
    assert_eq!(pr(&store)?["threadId"], worker);
    assert_eq!(pr(&store)?["via"], helper);
    store.detach_pr(&worker, PR)?;
    store.set_parent(&worker, &captain)?;
    Ok(())
}

/// Only threads this computer runs, above the new parent and under the
/// moved thread: its rows alone could not rule out a cycle another computer
/// makes at the same time, nor move PRs another computer holds.
#[test]
fn a_family_or_parent_line_on_another_computer_is_refused() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (captain, worker) = pair(&mut store)?;
    let chief = thread(&mut store, "Chief")?;
    let helper = thread(&mut store, "Helper")?;
    let warp = store.thread(&worker)?.warp;
    for id in [&chief, &helper] {
        store.assign_warp(id, warp.as_deref())?;
    }
    store.delegate(&captain, &chief)?;
    store.delegate(&helper, &worker)?;
    let elsewhere = |store: &Store, id: &str, host: &str| {
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.host',?2) WHERE id=?1",
            [id, host],
        )
    };
    let here = store.thread(&worker)?.host;
    for remote in [&chief, &helper] {
        elsewhere(&store, remote, "another-host")?;
        let error = store.set_parent(&worker, &captain).unwrap_err();
        assert!(format!("{error:#}").contains("this computer"), "{error:#}");
        assert_eq!(store.thread(&worker)?.parent, None);
        elsewhere(&store, remote, &here)?;
    }
    store.set_parent(&worker, &captain)?;
    Ok(())
}

/// A thread spawned under the new parent would carry the settings it hands
/// down; one moved there must already have them.
#[test]
fn a_move_needs_the_settings_the_parent_hands_down() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (captain, worker) = pair(&mut store)?;
    let flag = crate::team_sharing::LOCAL_ONLY_FLAG;
    let mut local = store.thread(&captain)?;
    local.flags.insert(flag.to_owned());
    store.save_thread(&local)?;
    let error = store.set_parent(&worker, &captain).unwrap_err();
    assert!(format!("{error:#}").contains(flag), "{error:#}");
    let mut moved = store.thread(&worker)?;
    moved.flags.insert(flag.to_owned());
    store.save_thread(&moved)?;
    store.set_parent(&worker, &captain)?;
    Ok(())
}

/// A thread shared with teammates shows them the threads under it, so
/// nothing moves under one, at any depth, without its own share.
#[test]
fn a_move_under_a_shared_thread_is_refused() -> Result<()> {
    use crate::team_sharing::{
        AclRecipient, AudienceKind, RecipientKind, SharePermission, ShareTargetKind, TeamSharingDb,
        UpsertShareInput,
    };
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (captain, worker) = pair(&mut store)?;
    let chief = thread(&mut store, "Chief")?;
    let warp = store.thread(&captain)?.warp;
    store.assign_warp(&chief, warp.as_deref())?;
    store.delegate(&captain, &chief)?;
    let host = store.thread(&chief)?.host;
    TeamSharingDb::open(root.path(), &host)?.upsert_share(UpsertShareInput {
        id: Some("share".into()),
        target_kind: ShareTargetKind::Thread,
        target_id: chief.clone(),
        host_ids: vec![host.clone()],
        audience_kind: AudienceKind::Peers,
        permission: SharePermission::Read,
        writes_paused: false,
        acl: vec![AclRecipient {
            kind: RecipientKind::Peer,
            id: "peer".into(),
        }],
    })?;
    let error = store.set_parent(&worker, &captain).unwrap_err();
    assert!(format!("{error:#}").contains("shared"), "{error:#}");
    assert_eq!(store.thread(&worker)?.parent, None);
    Ok(())
}

/// Only a standing child may sleep, so a thread waiting on a reminder it set
/// stays where it is until the reminder comes or it is woken.
#[test]
fn a_thread_with_a_reminder_is_refused_unless_it_is_standing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (captain, worker) = pair(&mut store)?;
    store.sleep_thread(
        &worker,
        "2099-06-15T09:00:00-07:00",
        "Check the build",
        false,
    )?;
    let error = store.set_parent(&worker, &captain).unwrap_err();
    assert!(format!("{error:#}").contains("reminder"), "{error:#}");
    assert_eq!(store.thread(&worker)?.parent, None);
    store.set_persistent(&worker, Some(Persistence::new(600)))?;
    store.sleep_thread(
        &worker,
        "2099-06-15T09:00:00-07:00",
        "Check the build",
        false,
    )?;
    store.set_parent(&worker, &captain)?;
    assert!(store.thread(&worker)?.reminder.is_some());
    Ok(())
}
