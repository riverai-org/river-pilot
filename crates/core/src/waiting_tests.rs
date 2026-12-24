use anyhow::Result;
use serde_json::{Value, json};

use crate::{
    delegation::{Caller, PeerKind, WatchScope},
    model::{Status, WaitingFor},
    nudge_tests::{FAR, PR, family, pr, reply, request, thread},
    store::Store,
};

/// `id` as every window is sent it.
fn row(store: &Store, id: &str) -> Result<Value> {
    Ok(serde_json::to_value(store.view(&store.thread(id)?)?)?)
}

/// `id` reads the events that woke it, then ends its turn with `text`.
fn wake(store: &mut Store, id: &str, text: &str) -> Result<()> {
    crate::agent::prepare_peer_wake(store, id)?.expect("an event wakes the thread");
    store.take_peers(id, None)?;
    assert_ne!(store.thread(id)?.waiting_for, Some(WaitingFor::default()));
    reply(store, id, text)
}

/// Nothing River Pilot runs on a clock starts a turn on `id`, however long
/// it waits, and a reminder set on it would not resume it.
fn never_wakes(store: &mut Store, id: &str) -> Result<()> {
    assert!(store.thread(id)?.nudge.is_none());
    assert!(store.open_task_signals(id)?.is_empty());
    assert!(!store.sleep_resumes(id)?);
    assert!(store.wake_nudges_due(FAR)?.is_empty());
    assert!(store.wake_due(FAR)?.is_empty());
    assert!(store.wake_requests_due(FAR)?.is_empty());
    assert!(store.queued(Some(id))?.is_empty());
    Ok(())
}

/// A new idle thread whose turn ended after it said what it waits for.
fn waiter(store: &mut Store, on: Option<&str>, text: Option<&str>) -> Result<String> {
    let id = thread(store, "Waiter")?;
    request(store, &id, Caller::User, "Get it signed off.")?;
    store.set_waiting(&id, on.map(Into::into), text.map(Into::into))?;
    reply(store, &id, "Waiting.")?;
    assert_eq!(store.thread(&id)?.status, Status::Idle);
    Ok(id)
}

fn waiting(store: &Store, id: &str) -> Result<Value> {
    Ok(row(store, id)?["waitingFor"].clone())
}

/// The driver's PR passed, it asked the captain for the go to merge, and the
/// captain's interim answer completed that request.
fn holding_a_merge(store: &mut Store) -> Result<(String, String)> {
    let driver = thread(store, "Driver")?;
    let captain = thread(store, "Captain")?;
    request(store, &driver, Caller::User, "Ship PR #41.")?;
    pr(store, &driver, "passed")?;
    let caller = Caller::Thread {
        thread: driver.clone(),
    };
    request(store, &captain, caller, "May I merge?")?;
    reply(store, &driver, "Asked the captain.")?;
    assert_eq!(store.thread(&driver)?.status, Status::Delegating);
    reply(store, &captain, "Hold. You are next.")?;
    wake(store, &driver, "Holding the merge until then.")?;
    assert!(!store.unresolved_work(&driver)?);
    Ok((driver, captain))
}

#[test]
fn an_idle_thread_holding_a_passed_pr_waits_to_merge_it_and_is_never_woken() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (driver, _) = holding_a_merge(&mut store)?;
    let shown = row(&store, &driver)?;
    assert_eq!(shown["status"], "idle");
    assert_eq!(shown["waitingFor"], json!({"prs": [41]}));
    assert!(shown.get("nudge").is_none());
    never_wakes(&mut store, &driver)
}

#[test]
fn a_passed_pr_still_completes_the_callers_request() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let caller = Caller::Thread {
        thread: parent.clone(),
    };
    request(&mut store, &child, caller, "Get PR #41 green.")?;
    pr(&mut store, &child, "passed")?;
    reply(&mut store, &child, "Green.")?;
    assert!(store.has_pending_peers(&parent)?);
    assert_eq!(row(&store, &child)?["waitingFor"], json!({"prs": [41]}));
    never_wakes(&mut store, &child)
}

/// `PR` as GitHub now reports it.
fn changed(store: &mut Store, id: &str, state: &str, draft: bool) -> Result<()> {
    store.save_pr(
        id,
        json!({"id":PR,"url":PR,"number":41,"title":"Change 41","state":state,"isDraft":draft,"checks":"passed","mergedAt":null}),
    )?;
    Ok(())
}

#[test]
fn a_pr_that_merged_closed_or_was_parked_as_a_draft_ends_the_wait() -> Result<()> {
    for (state, draft) in [("MERGED", false), ("CLOSED", false), ("OPEN", true)] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (driver, _) = holding_a_merge(&mut store)?;
        assert!(store.refresh_waiting(&driver)?.is_none(), "nothing new");
        changed(&mut store, &driver, state, draft)?;
        let thread = store.refresh_waiting(&driver)?.expect("the wait ended");
        assert_eq!(thread.waiting_for, None, "{state}, draft {draft}");
        assert_eq!(waiting(&store, &driver)?, Value::Null);
        changed(&mut store, &driver, "OPEN", false)?;
        assert!(store.refresh_waiting(&driver)?.is_some());
        assert_eq!(waiting(&store, &driver)?, json!({"prs": [41]}));
    }
    Ok(())
}

#[test]
fn a_hold_or_retirement_ends_the_wait_and_undoing_it_brings_it_back() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (driver, _) = holding_a_merge(&mut store)?;
    for (put, back) in [
        (json!({"hold": "Not now"}), json!({"hold": ""})),
        (
            json!({"placement": "retired"}),
            json!({"placement": "active"}),
        ),
    ] {
        for (mut patch, expected) in [(put, Value::Null), (back, json!({"prs": [41]}))] {
            patch["id"] = json!(driver);
            store.patch(patch)?;
            assert_eq!(waiting(&store, &driver)?, expected);
        }
    }
    store.patch(json!({"id": driver, "placement": "backlog"}))?;
    assert_eq!(waiting(&store, &driver)?, json!({"prs": [41]}));
    Ok(())
}

#[test]
fn a_subthreads_pr_is_the_parents_to_merge_too() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let caller = Caller::Thread {
        thread: parent.clone(),
    };
    request(&mut store, &parent, Caller::User, "Ship it.")?;
    request(&mut store, &child, caller, "Open PR #41.")?;
    pr(&mut store, &child, "passed")?;
    assert_eq!(store.pr_threads(PR)?, [parent.clone(), child.clone()]);
    reply(&mut store, &child, "Opened.")?;
    assert_eq!(waiting(&store, &child)?, json!({"prs": [41]}));
    store.finish_delegation(&child, Some(&parent))?;
    assert_eq!(waiting(&store, &child)?, Value::Null);
    store.take_peers(&parent, None)?;
    reply(&mut store, &parent, "Not merged yet.")?;
    assert_eq!(waiting(&store, &parent)?, json!({"prs": [41]}));
    never_wakes(&mut store, &parent)?;

    // Brought back as its own thread, the subthread takes its PR with it and
    // waits on it; the parent no longer holds it.
    store.make_independent(&child)?;
    store.patch(json!({"id": child, "placement": "active"}))?;
    store.refresh_waiting(&parent)?;
    assert_eq!(waiting(&store, &child)?, json!({"prs": [41]}));
    assert_eq!(waiting(&store, &parent)?, Value::Null);
    Ok(())
}

#[test]
fn a_pr_record_without_a_number_shows_no_wait_and_breaks_no_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store, "Driver")?;
    request(&mut store, &id, Caller::User, "Ship it.")?;
    store.save_pr(
        &id,
        json!({"id":PR,"url":PR,"title":"Change","state":"OPEN","checks":"passed","mergedAt":null}),
    )?;
    reply(&mut store, &id, "Holding.")?;
    assert_eq!(store.thread(&id)?.status, Status::Idle);
    assert_eq!(waiting(&store, &id)?, Value::Null);
    Ok(())
}

#[tokio::test]
async fn a_hold_quiets_what_a_thread_said_and_a_deleted_waiter_strands_no_other() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let captain = thread(&mut store, "Captain")?;
    for (on, text) in [(Some(captain.as_str()), None), (None, Some("the bank"))] {
        let id = waiter(&mut store, on, text)?;
        store.patch(json!({"id": id, "hold": "Not now"}))?;
        assert_eq!(waiting(&store, &id)?, Value::Null);
        store.set_waiting(&id, on.map(Into::into), text.map(Into::into))?;
        assert_eq!(waiting(&store, &id)?, Value::Null);
    }
    let gone = waiter(&mut store, Some(&captain), None)?;
    let left = waiter(&mut store, Some(&captain), None)?;
    assert_eq!(store.mark_deleted(&gone)?.waiting_for, None);
    // A row an older build deleted keeps its wait.
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.waitingFor',json_object('thread',?2)) WHERE id=?1",
        [&gone, &captain],
    )?;
    store.patch(json!({"id": captain, "placement": "retired"}))?;
    let (core, _) = crate::nudge_tests::core(root.path(), store)?;
    crate::waiting::end_unanswerable(&core)?;
    let mut store = core.state.store.lock();
    assert_eq!(waiting(&store, &left)?, Value::Null);
    never_wakes(&mut store, &left)
}

#[test]
fn a_named_wait_lasts_until_that_thread_sends_something() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let captain = thread(&mut store, "Captain")?;
    let other = thread(&mut store, "Other")?;
    let id = waiter(&mut store, Some(&captain), None)?;
    let named = json!({"thread": captain});
    assert_eq!(waiting(&store, &id)?, named);
    never_wakes(&mut store, &id)?;

    store.post_peer(&id, &other, None, PeerKind::Message, "By the way.")?;
    wake(&mut store, &id, "Noted.")?;
    assert_eq!(waiting(&store, &id)?, named, "another thread's news");

    store.subscribe(&id, WatchScope::Thread, Some(&captain))?;
    request(&mut store, &captain, Caller::User, "Something else.")?;
    reply(&mut store, &captain, "Done with something else.")?;
    let digests = store.watch_digest(&captain, crate::delegation::Settled::Replied)?;
    assert_eq!(digests.len(), 1);
    wake(&mut store, &id, "Not my answer.")?;
    assert_eq!(waiting(&store, &id)?, named, "a watch digest");

    store.post_peer(&id, &captain, None, PeerKind::Message, "Go.")?;
    wake(&mut store, &id, "Done.")?;
    assert_eq!(waiting(&store, &id)?, Value::Null, "the answer");
    Ok(())
}

#[test]
fn a_wait_in_words_ends_with_the_next_turn_and_every_wait_with_a_new_request() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let captain = thread(&mut store, "Captain")?;
    let words = waiter(&mut store, None, Some(" the signed contract "))?;
    assert_eq!(
        waiting(&store, &words)?,
        json!({"text": "the signed contract"})
    );
    never_wakes(&mut store, &words)?;
    store.post_peer(&words, &captain, None, PeerKind::Message, "It came.")?;
    wake(&mut store, &words, "Filed.")?;
    assert_eq!(waiting(&store, &words)?, Value::Null);

    for (on, text) in [(Some(captain.as_str()), None), (None, Some("the bank"))] {
        let id = waiter(&mut store, on, text)?;
        request(&mut store, &id, Caller::User, "Do something else.")?;
        reply(&mut store, &id, "Done.")?;
        assert_eq!(waiting(&store, &id)?, Value::Null);
    }
    Ok(())
}

#[test]
fn a_wait_is_for_one_live_other_thread_or_in_words_and_can_be_taken_back() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let captain = thread(&mut store, "Captain")?;
    let id = waiter(&mut store, Some(&captain), None)?;
    for (on, text) in [
        (Some(id.clone()), None),
        (Some("nobody".into()), None),
        (Some(captain.clone()), Some("a sign".into())),
    ] {
        assert!(store.set_waiting(&id, on, text).is_err());
    }
    assert_eq!(waiting(&store, &id)?, json!({"thread": captain}));
    assert_eq!(
        store.set_waiting(&id, None, Some(" ".into()))?.waiting_for,
        None
    );
    store.patch(json!({"id": captain, "placement": "retired"}))?;
    assert!(store.set_waiting(&id, Some(captain), None).is_err());
    Ok(())
}

#[test]
fn an_open_task_keeps_its_nudge_and_a_wait_does_not_change_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let captain = thread(&mut store, "Captain")?;
    let id = thread(&mut store, "Driver")?;
    request(&mut store, &id, Caller::User, "Ship PR #41.")?;
    pr(&mut store, &id, "failed")?;
    store.set_waiting(&id, Some(captain.clone()), None)?;
    reply(&mut store, &id, "Waiting.")?;
    let thread = store.thread(&id)?;
    assert_eq!(
        thread.waiting_for,
        Some(WaitingFor {
            thread: Some(captain),
            text: None,
            prs: vec![41],
        })
    );
    let nudge = thread.nudge.expect("an open task");
    assert_eq!(nudge.task, "PR #41: checks failed");
    assert!(nudge.due.is_some());
    assert_eq!(store.wake_nudges_due(FAR)?.len(), 1);
    Ok(())
}

#[test]
fn state_says_that_an_idle_thread_waits_but_not_for_what() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (driver, captain) = holding_a_merge(&mut store)?;
    store.set_delegate(&captain, true)?;
    let listed = |store: &Store| -> Result<Value> {
        let state = store.state(&captain, Default::default())?;
        let threads = state["threads"].as_array().unwrap();
        Ok(threads.iter().find(|t| t["id"] == driver).unwrap().clone())
    };
    let idle = listed(&store)?;
    assert_eq!(idle["waiting"], true);
    assert!(idle.get("waitingFor").is_none());
    assert!(idle.get("openTask").is_none());
    request(&mut store, &driver, Caller::User, "How is it going?")?;
    assert!(listed(&store)?.get("waiting").is_none());
    Ok(())
}

#[tokio::test]
async fn a_merged_or_detached_pr_updates_the_row_at_once() -> Result<()> {
    for detach in [false, true] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (driver, _) = holding_a_merge(&mut store)?;
        let (core, events) = crate::nudge_tests::core(root.path(), store)?;
        if detach {
            crate::workflow::execute(&core, &driver, "detach_pr", json!({"url": PR}), false)
                .await?;
        } else {
            crate::workflow::record_pr(
                &core,
                &driver,
                json!({"id":PR,"url":PR,"number":41,"title":"Change 41","state":"MERGED","checks":"passed","mergedAt":"2026-01-01T00:00:00Z"}),
            )?;
        }
        let sent = events.emitted.lock();
        let row = sent
            .iter()
            .rfind(|event| event["kind"] == "thread" && event["threadId"] == driver)
            .expect("the row is announced");
        assert_eq!(row["thread"]["status"], "idle");
        assert_eq!(row["thread"]["waitingFor"], Value::Null, "detach {detach}");
        never_wakes(&mut core.state.store.lock(), &driver)?;
    }
    Ok(())
}

#[test]
fn the_status_board_names_the_thread_with_what_it_waits_for() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (driver, _) = holding_a_merge(&mut store)?;
    let part = |store: &Store| -> Result<Value> {
        let page = crate::status_board::page(&store.conn, &store.host, &Default::default())?;
        let parts = page["events"].as_array().unwrap().iter();
        Ok(parts
            .flat_map(|event| event["parts"].as_array().into_iter().flatten())
            .find(|part| part["kind"] == "thread" && part["id"] == driver)
            .expect("the board names the thread")
            .clone())
    };
    assert_eq!(part(&store)?["waitingFor"], json!({"prs": [41]}));
    assert!(part(&store)?.get("openTask").is_none());
    changed(&mut store, &driver, "MERGED", false)?;
    store.refresh_waiting(&driver)?;
    assert!(part(&store)?.get("waitingFor").is_none());
    Ok(())
}

#[test]
fn an_imported_thread_waits_for_no_thread_of_the_store_it_left() -> Result<()> {
    let (from, to) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let mut store = Store::open(from.path())?;
    let captain = thread(&mut store, "Captain")?;
    let id = waiter(&mut store, Some(&captain), None)?;
    let mut destination = Store::open(to.path())?;
    let (_, imported) = destination.import_thread(&store.manifest(&id)?, "h1", "Laptop")?;
    assert_eq!(imported.waiting_for, None);
    assert_eq!(waiting(&destination, &id)?, Value::Null);
    Ok(())
}

/// A PR goes with a thread put under another and back again, and what each
/// holder waits on follows it at once.
#[tokio::test]
async fn a_moved_threads_pr_wait_follows_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let captain = thread(&mut store, "Captain")?;
    let worker = thread(&mut store, "Worker")?;
    let warp = store.create_warp("Project")?;
    for id in [&captain, &worker] {
        store.assign_warp(id, Some(&warp.id))?;
        request(&mut store, id, Caller::User, "Ship it.")?;
    }
    pr(&mut store, &worker, "passed")?;
    for id in [&captain, &worker] {
        reply(&mut store, id, "Not merged yet.")?;
    }
    assert_eq!(waiting(&store, &worker)?, json!({"prs": [41]}));
    assert_eq!(waiting(&store, &captain)?, Value::Null);
    let (core, _) = crate::nudge_tests::core(root.path(), store)?;
    let act = |action| crate::action::dispatch(&core, crate::action::Actor::User, action);

    act(crate::action::Action::SetParent {
        id: worker.clone(),
        parent: captain.clone(),
    })
    .await?;
    let waits = |id: &str| waiting(&core.state.store.lock(), id);
    assert_eq!(waits(&captain)?, json!({"prs": [41]}));
    act(crate::action::Action::MakeIndependent { id: worker.clone() }).await?;
    assert_eq!(waits(&captain)?, Value::Null);
    assert_eq!(waits(&worker)?, json!({"prs": [41]}));
    Ok(())
}

/// A store from before PRs followed their thread can hold a grandchild's PR
/// on a thread that is no longer its ancestor. Making the grandchild
/// independent takes the PR from there, and that thread's wait follows.
#[tokio::test]
async fn a_pr_left_on_a_former_ancestor_comes_back_and_its_wait_follows() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let top = thread(&mut store, "Chief")?;
    let middle = thread(&mut store, "Captain")?;
    let bottom = thread(&mut store, "Worker")?;
    let warp = store.create_warp("Project")?;
    for id in [&top, &middle, &bottom] {
        store.assign_warp(id, Some(&warp.id))?;
    }
    store.delegate(&middle, &top)?;
    store.delegate(&bottom, &middle)?;
    pr(&mut store, &bottom, "passed")?;
    // What an earlier make_independent left: the middle thread detached,
    // the PR still on the top one.
    let mut detached = store.thread(&middle)?;
    detached.parent = None;
    detached.delegation = None;
    store.save_thread(&detached)?;
    request(&mut store, &top, Caller::User, "Ship it.")?;
    reply(&mut store, &top, "Not merged yet.")?;
    assert_eq!(waiting(&store, &top)?, json!({"prs": [41]}));
    let (core, _) = crate::nudge_tests::core(root.path(), store)?;
    crate::action::dispatch(
        &core,
        crate::action::Actor::User,
        crate::action::Action::MakeIndependent { id: bottom.clone() },
    )
    .await?;
    let store = core.state.store.lock();
    assert_eq!(store.pr_threads(PR)?, std::slice::from_ref(&bottom));
    assert_eq!(waiting(&store, &top)?, Value::Null);
    Ok(())
}
