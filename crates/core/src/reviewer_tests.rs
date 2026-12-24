use anyhow::Result;
use serde_json::json;
use uuid::Uuid;

use crate::{
    delegation::{Caller, PeerKind, RequestState},
    model::{Delegation, Placement, Role, Status, Workspace},
    store::Store,
};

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

fn pair(store: &mut Store) -> Result<(String, String)> {
    let author = thread(store, "Worker")?;
    let reviewer = thread(store, "Review: ada/branch")?;
    let warp = store.create_warp("Project")?;
    store.assign_warp(&author, Some(&warp.id))?;
    store.assign_warp(&reviewer, Some(&warp.id))?;
    let mut spawned = store.thread(&reviewer)?;
    spawned.role = Some(Role::Reviewer {
        author: author.clone(),
    });
    store.save_thread(&spawned)?;
    Ok((author, reviewer))
}

fn request(store: &mut Store, id: &str, caller: Caller) -> Result<String> {
    let (message, _) =
        store.enqueue_request(id, "Review it".into(), Vec::new(), Vec::new(), caller, None)?;
    store.claim_queued(id, Some(&message.id))?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":"Review it"}]}}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    Ok(message.id)
}

fn report(store: &mut Store, id: &str, text: &str) -> Result<()> {
    let item = Uuid::new_v4().to_string();
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":item,"threadId":id,"kind":"assistant","state":"complete","text":text}}))?;
    store.event(
        &json!({"kind":"reply","threadId":id,"inputId":store.thread(id)?.request_id,"itemId":item}),
    )?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    Ok(())
}

#[test]
fn reviewer_role_is_stored_and_old_rows_have_none() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (author, reviewer) = pair(&mut store)?;
    assert_eq!(store.thread(&author)?.role, None);
    assert_eq!(
        store.thread(&reviewer)?.role,
        Some(Role::Reviewer {
            author: author.clone()
        })
    );
    let wire = serde_json::to_value(store.thread(&reviewer)?)?;
    assert_eq!(wire["role"], json!({"kind":"reviewer","author":author}));
    let legacy: crate::model::Thread = serde_json::from_value(
        serde_json::to_value(store.thread(&author)?)?
            .as_object_mut()
            .map(|body| {
                body.remove("role");
                json!(body)
            })
            .unwrap(),
    )?;
    assert_eq!(legacy.role, None);
    Ok(())
}

#[test]
fn reviewer_retires_after_its_report_reaches_the_author() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (author, reviewer) = pair(&mut store)?;
    let request = request(
        &mut store,
        &reviewer,
        Caller::Thread {
            thread: author.clone(),
        },
    )?;
    let item = "report";
    store.event(&json!({"kind":"item","threadId":reviewer,"item":{"id":item,"threadId":reviewer,"kind":"assistant","state":"complete","text":"No findings."}}))?;
    store.event(&json!({"kind":"reply","threadId":reviewer,"inputId":request,"itemId":item}))?;
    assert_eq!(store.thread(&reviewer)?.placement, Placement::Active);
    assert!(!store.has_pending_peers(&author)?);

    store.event(&json!({"kind":"status","threadId":reviewer,"status":"idle"}))?;
    let retired = store.thread(&reviewer)?;
    assert_eq!(retired.placement, Placement::Retired);
    assert_eq!(retired.status, Status::Idle);
    assert!(store.requests(&reviewer, RequestState::Active)?.is_empty());
    let (events, _) = store.take_peers(&author, None)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, PeerKind::Result);
    assert_eq!(events[0].from, reviewer);
    assert_eq!(events[0].request_id.as_deref(), Some(request.as_str()));
    assert_eq!(events[0].text, "No findings.");
    assert!(store.settled(&reviewer)?);
    Ok(())
}

#[test]
fn follow_up_request_reactivates_a_retired_reviewer_until_it_reports_again() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (author, reviewer) = pair(&mut store)?;
    let caller = Caller::Thread {
        thread: author.clone(),
    };
    request(&mut store, &reviewer, caller.clone())?;
    report(&mut store, &reviewer, "Two findings.")?;
    assert_eq!(store.thread(&reviewer)?.placement, Placement::Retired);
    store.take_peers(&author, None)?;

    assert!(
        store
            .post_peer(&reviewer, &author, None, PeerKind::Message, "Fixed.")
            .is_err()
    );
    let again = request(&mut store, &reviewer, caller)?;
    assert_eq!(store.thread(&reviewer)?.placement, Placement::Active);
    assert_eq!(store.thread(&reviewer)?.status, Status::Running);
    report(&mut store, &reviewer, "Clean now.")?;
    assert_eq!(store.thread(&reviewer)?.placement, Placement::Retired);
    let (events, _) = store.take_peers(&author, None)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].request_id.as_deref(), Some(again.as_str()));
    assert_eq!(events[0].text, "Clean now.");
    Ok(())
}

#[test]
fn reviewer_stays_when_the_report_goes_to_the_user_or_a_request_is_queued() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (author, reviewer) = pair(&mut store)?;
    request(&mut store, &reviewer, Caller::User)?;
    report(&mut store, &reviewer, "For the user.")?;
    assert_eq!(store.thread(&reviewer)?.placement, Placement::Active);

    let caller = Caller::Thread {
        thread: author.clone(),
    };
    request(&mut store, &reviewer, caller.clone())?;
    store.enqueue_request(
        &reviewer,
        "Re-review".into(),
        Vec::new(),
        Vec::new(),
        caller,
        None,
    )?;
    report(&mut store, &reviewer, "First pass.")?;
    assert_eq!(store.thread(&reviewer)?.placement, Placement::Active);
    assert_eq!(store.queued(Some(&reviewer))?.len(), 1);
    Ok(())
}

#[test]
fn ordinary_top_level_threads_never_auto_retire() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (author, worker) = pair(&mut store)?;
    let mut plain = store.thread(&worker)?;
    plain.role = None;
    store.save_thread(&plain)?;
    request(
        &mut store,
        &worker,
        Caller::Thread {
            thread: author.clone(),
        },
    )?;
    report(&mut store, &worker, "Done.")?;
    assert_eq!(store.thread(&worker)?.placement, Placement::Active);
    assert_eq!(store.take_peers(&author, None)?.0.len(), 1);
    Ok(())
}

#[test]
fn a_reviewer_waiting_on_a_decision_stays_until_it_reports() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (author, reviewer) = pair(&mut store)?;
    request(
        &mut store,
        &reviewer,
        Caller::Thread {
            thread: author.clone(),
        },
    )?;
    store.ask(
        &reviewer,
        json!({"questions":[{"question":"Is the rename intended?"}]}),
    )?;
    report(
        &mut store,
        &reviewer,
        "Asked whether the rename is intended.",
    )?;
    let waiting = store.thread(&reviewer)?;
    assert_eq!(waiting.placement, Placement::Active);
    assert_eq!(store.requests(&reviewer, RequestState::Active)?.len(), 1);
    assert!(!store.has_pending_peers(&author)?);
    Ok(())
}

/// A reviewer spawned as its author's child: its report is the accepted
/// result, so it finishes and retires the way a top-level reviewer does,
/// and its author is left with nothing to accept.
#[test]
fn a_child_reviewer_finishes_and_retires_when_its_report_reaches_its_parent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (author, reviewer) = pair(&mut store)?;
    store.delegate(&reviewer, &author)?;
    let caller = Caller::Thread {
        thread: author.clone(),
    };
    request(&mut store, &reviewer, caller.clone())?;
    assert!(store.unresolved_children(&author)?);
    report(&mut store, &reviewer, "One finding.")?;

    let finished = store.thread(&reviewer)?;
    assert_eq!(finished.placement, Placement::Retired);
    assert_eq!(finished.parent.as_deref(), Some(author.as_str()));
    assert_eq!(finished.delegation, Some(Delegation::Finished));
    assert!(!store.unresolved_children(&author)?);
    let (events, _) = store.take_peers(&author, None)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].text, "One finding.");
    // Accepting it again, as an author that does not know it is done would.
    store.finish_delegation(&reviewer, Some(&author))?;

    let again = request(&mut store, &reviewer, caller)?;
    assert_eq!(store.thread(&reviewer)?.placement, Placement::Active);
    assert_eq!(
        store.thread(&reviewer)?.delegation,
        Some(Delegation::Working)
    );
    assert!(store.unresolved_children(&author)?);
    report(&mut store, &reviewer, "Clean now.")?;
    assert_eq!(store.thread(&reviewer)?.placement, Placement::Retired);
    assert!(!store.unresolved_children(&author)?);
    let (events, _) = store.take_peers(&author, None)?;
    assert_eq!(events[0].request_id.as_deref(), Some(again.as_str()));
    Ok(())
}

/// A child reviewer that reports to another thread than its parent leaves
/// its result for the parent to accept.
#[test]
fn a_child_reviewer_reporting_elsewhere_still_awaits_its_parent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (author, reviewer) = pair(&mut store)?;
    let other = thread(&mut store, "Captain")?;
    let warp = store.thread(&author)?.warp;
    store.assign_warp(&other, warp.as_deref())?;
    store.delegate(&reviewer, &author)?;
    request(&mut store, &reviewer, Caller::Thread { thread: other })?;
    report(&mut store, &reviewer, "One finding.")?;
    let waiting = store.thread(&reviewer)?;
    assert_eq!(waiting.placement, Placement::Active);
    assert!(waiting.awaiting_review());
    assert!(store.unresolved_children(&author)?);
    Ok(())
}

/// A user's message steered into the review does not keep the parent from
/// receiving the report, so the child reviewer still finishes.
#[test]
fn a_child_reviewer_steered_by_the_user_still_finishes_with_its_parent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (author, reviewer) = pair(&mut store)?;
    store.delegate(&reviewer, &author)?;
    request(
        &mut store,
        &reviewer,
        Caller::Thread {
            thread: author.clone(),
        },
    )?;
    let (steer, _) = store.enqueue_request(
        &reviewer,
        "Check the migration too".into(),
        Vec::new(),
        Vec::new(),
        Caller::User,
        None,
    )?;
    store.claim_queued(&reviewer, Some(&steer.id))?;
    store.event(&json!({"kind":"modelItem","threadId":reviewer,"item":{"type":"message","id":steer.id,"role":"user","content":[{"type":"input_text","text":"Check the migration too"}]}}))?;
    report(&mut store, &reviewer, "Two findings.")?;
    let finished = store.thread(&reviewer)?;
    assert_eq!(finished.placement, Placement::Retired);
    assert_eq!(finished.delegation, Some(Delegation::Finished));
    assert!(!store.unresolved_children(&author)?);
    assert_eq!(store.take_peers(&author, None)?.0.len(), 1);
    Ok(())
}

/// An open task holds the parent's request open: no report reached it, so
/// the child reviewer neither finishes nor retires.
#[test]
fn a_child_reviewer_with_an_open_task_stays_until_it_reports() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (author, reviewer) = pair(&mut store)?;
    store.delegate(&reviewer, &author)?;
    request(
        &mut store,
        &reviewer,
        Caller::Thread {
            thread: author.clone(),
        },
    )?;
    store.create_plan(
        &reviewer,
        json!({"name":"Review","overview":"Review it","plan":"# Steps","todos":[
            {"id":"a","content":"Read the diff","status":"in_progress"}
        ]}),
    )?;
    report(&mut store, &reviewer, "Halfway.")?;
    let open = store.thread(&reviewer)?;
    assert_eq!(open.placement, Placement::Active);
    assert_ne!(open.delegation, Some(Delegation::Finished));
    assert_eq!(store.requests(&reviewer, RequestState::Active)?.len(), 1);
    assert!(store.unresolved_children(&author)?);
    assert!(!store.has_pending_peers(&author)?);
    Ok(())
}
