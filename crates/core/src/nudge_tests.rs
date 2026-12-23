use std::sync::Arc;

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    delegation::{Caller, PeerKind, RequestState, WatchScope},
    model::{Delegation, Persistence, RuntimeEvent, Status, Workspace},
    nudge::MAX_NUDGES,
    store::Store,
};

pub(crate) const FAR: &str = "2099-06-15T16:00:00.000Z";
pub(crate) const PR: &str = "https://github.com/river-pilot/repo/pull/41";

pub(crate) fn thread(store: &mut Store, title: &str) -> Result<String> {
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

pub(crate) fn family(store: &mut Store) -> Result<(String, String)> {
    let parent = thread(store, "Chief of Staff")?;
    let child = thread(store, "Worker")?;
    let warp = store.create_warp("Family")?;
    store.assign_warp(&parent, Some(&warp.id))?;
    store.assign_warp(&child, Some(&warp.id))?;
    store.delegate(&child, &parent)?;
    Ok((parent, child))
}

pub(crate) fn request(store: &mut Store, id: &str, caller: Caller, text: &str) -> Result<String> {
    let (message, _) =
        store.enqueue_request(id, text.into(), Vec::new(), Vec::new(), caller, None)?;
    store.claim_queued(id, Some(&message.id))?;
    start(store, id, &message.id, text)?;
    Ok(message.id)
}

fn start(store: &mut Store, id: &str, message: &str, text: &str) -> Result<()> {
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message,"role":"user","content":[{"type":"input_text","text":text}]}}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    Ok(())
}

pub(crate) fn reply(store: &mut Store, id: &str, text: &str) -> Result<()> {
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":Uuid::new_v4().to_string(),"threadId":id,"kind":"assistant","state":"complete","text":text}}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    Ok(())
}

pub(crate) fn pr(store: &mut Store, id: &str, checks: &str) -> Result<()> {
    store.save_pr(
        id,
        json!({"id":PR,"url":PR,"number":41,"title":"Change 41","state":"OPEN","checks":checks,"mergedAt":null}),
    )?;
    Ok(())
}

fn nudge_due(store: &mut Store, id: &str) -> Result<()> {
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.nudge.due','2000-01-01T00:00:00.000Z') WHERE id=?1",
        [id],
    )?;
    Ok(())
}

fn consume_nudge(store: &mut Store, id: &str) -> Result<String> {
    let woke = store.wake_nudges_due(FAR)?;
    assert_eq!(woke.len(), 1);
    let (_, message) = &woke[0];
    assert!(message.scheduled);
    assert!(message.from.is_none());
    store.claim_queued(id, None)?.expect("nudge request starts");
    start(store, id, &message.id, &message.prompt)?;
    Ok(message.prompt.clone())
}

fn peers(store: &mut Store, id: &str) -> Result<Vec<Value>> {
    crate::store::rows(
        &store.conn,
        "SELECT body FROM peer_inbox WHERE recipient=?1 ORDER BY seq",
        [id],
    )
}

#[test]
fn idle_with_a_pr_still_checking_holds_the_request_and_arms_the_nudge() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let id = request(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
        "Drive PR #41 green and report.",
    )?;
    pr(&mut store, &child, "pending")?;
    reply(&mut store, &child, "Waiting.")?;
    let thread = store.thread(&child)?;
    assert_eq!(thread.status, Status::Idle);
    assert_eq!(thread.delegation, Some(Delegation::Working));
    let nudge = thread.nudge.expect("open task recorded");
    assert_eq!(
        nudge.task,
        format!(
            "request from Chief of Staff ({id}): Drive PR #41 green and report. / PR #41: checks pending"
        )
    );
    assert_eq!(nudge.count, 0);
    let due = DateTime::parse_from_rfc3339(nudge.due.as_deref().expect("nudge armed"))?
        .with_timezone(&Utc);
    let delay = (due - Utc::now()).num_seconds();
    assert!((590..=600).contains(&delay), "{delay}");
    assert_eq!(store.requests(&child, RequestState::Active)?.len(), 1);
    assert!(peers(&mut store, &parent)?.is_empty());
    assert!(store.unresolved_work(&parent)?);
    assert_eq!(store.wake_due(FAR)?.len(), 0);
    assert_eq!(store.wake_requests_due(FAR)?.len(), 0);

    reply(&mut store, &child, "Still waiting.")?;
    assert_eq!(store.thread(&child)?.nudge.unwrap().count, 0);
    store.finish_delegation(&child, Some(&parent))?;
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    assert!(store.thread(&child)?.nudge.is_none());
    assert_eq!(peers(&mut store, &parent)?.len(), 1);
    Ok(())
}

#[test]
fn plan_task_in_progress_is_an_open_task_and_a_user_request_still_completes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store, "Builder")?;
    request(&mut store, &id, Caller::User, "Build the feature")?;
    store.create_plan(
        &id,
        json!({"name":"Feature","overview":"Build it","plan":"# Steps","todos":[
            {"id":"a","content":"Write the migration that adds the column","status":"completed"},
            {"id":"b","content":"Wire the endpoint","status":"in_progress"}
        ]}),
    )?;
    reply(&mut store, &id, "Pausing here.")?;
    let thread = store.thread(&id)?;
    assert_eq!(
        thread.nudge.as_ref().unwrap().task,
        "plan task \"Wire the endpoint\" in_progress"
    );
    assert!(thread.nudge.as_ref().unwrap().due.is_some());
    assert!(store.requests(&id, RequestState::Active)?.is_empty());
    Ok(())
}

#[test]
fn a_draft_pr_or_cancelled_checks_leave_no_open_task() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    request(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
        "Park PR #41 as a draft.",
    )?;
    store.save_pr(
        &child,
        json!({"id":PR,"url":PR,"number":41,"title":"Change 41","state":"OPEN","isDraft":true,"checks":"failed","mergedAt":null}),
    )?;
    reply(&mut store, &child, "Parked.")?;
    assert!(store.thread(&child)?.nudge.is_none());
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    for (draft, checks) in [(true, "pending"), (true, "cancelled"), (false, "cancelled")] {
        store.save_pr(
            &child,
            json!({"id":PR,"url":PR,"number":41,"title":"Change 41","state":"OPEN","isDraft":draft,"checks":checks,"mergedAt":null}),
        )?;
        assert!(
            store.open_task_signals(&child)?.is_empty(),
            "isDraft {draft}, checks {checks}"
        );
    }
    store.save_pr(
        &child,
        json!({"id":PR,"url":PR,"number":41,"title":"Change 41","state":"OPEN","isDraft":false,"checks":"failed","mergedAt":null}),
    )?;
    assert_eq!(
        store.open_task_signals(&child)?,
        vec!["PR #41: checks failed"]
    );
    Ok(())
}

#[test]
fn explicit_waits_leave_no_open_task() -> Result<()> {
    for wait in ["sleep", "question", "decision", "tool"] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (parent, child) = if wait == "sleep" {
            let parent = thread(&mut store, "Chief of Staff")?;
            let child = thread(&mut store, "Worker")?;
            let warp = store.create_warp("Pair")?;
            store.assign_warp(&parent, Some(&warp.id))?;
            store.assign_warp(&child, Some(&warp.id))?;
            (parent, child)
        } else {
            family(&mut store)?
        };
        request(
            &mut store,
            &child,
            Caller::Thread {
                thread: parent.clone(),
            },
            "Drive PR #41 green.",
        )?;
        pr(&mut store, &child, "pending")?;
        match wait {
            "sleep" => {
                store.sleep_thread(&child, FAR, "Check CI", true)?;
                reply(&mut store, &child, "Sleeping until CI finishes.")?;
                let thread = store.thread(&child)?;
                assert_eq!(thread.status, Status::Idle);
                assert!(!thread.sleep.unwrap().pending);
                assert_eq!(store.requests(&child, RequestState::Active)?.len(), 1);
                assert!(peers(&mut store, &parent)?.is_empty());
            }
            "question" => {
                store.ask_question(
                    &child,
                    json!({"questions":[{"question":"Merge over the flaky check?"}]}),
                )?;
                reply(&mut store, &child, "Asked.")?;
                assert_eq!(store.thread(&child)?.status, Status::Idle);
                assert_eq!(store.requests(&child, RequestState::Active)?.len(), 1);
                assert!(peers(&mut store, &parent)?.is_empty());
            }
            "decision" => {
                store.ask(
                    &child,
                    json!({"questions":[{"question":"Merge over the flaky check?"}]}),
                )?;
                reply(&mut store, &child, "Asked.")?;
                assert_eq!(store.thread(&child)?.status, Status::Idle);
                assert_eq!(store.requests(&child, RequestState::Active)?.len(), 1);
                assert!(peers(&mut store, &parent)?.is_empty());
            }
            "tool" => {
                store.event(
                    &json!({"kind":"tools","threadId":child,"running":["watch_pr"],"waiting":true}),
                )?;
                store.event(&json!({"kind":"item","threadId":child,"item":{"id":"w","threadId":child,"kind":"assistant","state":"complete","text":"Watching."}}))?;
                let thread = store.thread(&child)?;
                assert_eq!(thread.status, Status::Running);
                assert!(thread.waiting_on_tools);
            }
            _ => unreachable!(),
        }
        assert!(store.thread(&child)?.nudge.is_none(), "{wait}");
        assert!(store.wake_nudges_due(FAR)?.is_empty(), "{wait}");
    }
    Ok(())
}

#[test]
fn armed_nudges_respect_later_retirement_hold_and_pause() -> Result<()> {
    for change in ["retire", "hold", "pause"] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let id = thread(&mut store, "Builder")?;
        request(&mut store, &id, Caller::User, "Drive PR green")?;
        pr(&mut store, &id, "pending")?;
        reply(&mut store, &id, "Waiting for checks")?;
        nudge_due(&mut store, &id)?;
        assert!(store.thread(&id)?.nudge.unwrap().due.is_some());
        match change {
            "retire" => {
                store.patch(json!({"id":id,"placement":"retired"}))?;
                assert!(store.thread(&id)?.nudge.is_none());
            }
            "hold" => {
                store.patch(json!({"id":id,"hold":"Wait for approval"}))?;
            }
            "pause" => store.pause_queue(&id)?,
            _ => unreachable!(),
        }
        let before = store.thread(&id)?;
        assert!(store.wake_nudges_due(FAR)?.is_empty(), "{change}");
        assert!(store.queued(Some(&id))?.is_empty(), "{change}");
        assert_eq!(
            serde_json::to_value(store.thread(&id)?)?,
            serde_json::to_value(before)?,
            "{change}"
        );
    }
    Ok(())
}

#[test]
fn the_nudge_names_the_request_and_caller_and_a_real_reply_completes_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let id = request(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
        "Drive PR #41 green and report.",
    )?;
    pr(&mut store, &child, "pending")?;
    reply(&mut store, &child, "Waiting.")?;
    assert!(store.wake_nudges_due(&Utc::now().to_rfc3339())?.is_empty());
    nudge_due(&mut store, &child)?;
    let prompt = consume_nudge(&mut store, &child)?;
    assert_eq!(
        prompt,
        format!(
            "You went idle with an open task: request from Chief of Staff ({id}): Drive PR #41 green and report. / PR #41: checks pending. Either finish it, wait on it explicitly (watch_pr, warp wait, sleep_thread, ask_question), or reply to the caller saying what blocks you. Do not end a turn with the task open."
        )
    );
    let thread = store.thread(&child)?;
    assert_eq!(thread.status, Status::Running);
    let nudge = thread.nudge.unwrap();
    assert_eq!((nudge.count, nudge.due, nudge.task.as_str()), (1, None, ""));
    assert!(store.wake_nudges_due(FAR)?.is_empty());

    pr(&mut store, &child, "passed")?;
    reply(&mut store, &child, "PR #41 is green.")?;
    let thread = store.thread(&child)?;
    assert_eq!(thread.status, Status::Idle);
    assert!(thread.nudge.is_none());
    assert_eq!(thread.delegation, Some(Delegation::ResultReady));
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    let results = peers(&mut store, &parent)?;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["kind"], "result");
    assert_eq!(results[0]["requestId"], id);
    assert_eq!(results[0]["text"], "PR #41 is green.");
    Ok(())
}

#[test]
fn the_third_nudge_ends_in_a_blocker_and_the_held_result() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let id = request(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
        "Drive PR #41 green.",
    )?;
    pr(&mut store, &child, "failed")?;
    reply(&mut store, &child, "Waiting.")?;
    for round in 1..=MAX_NUDGES {
        nudge_due(&mut store, &child)?;
        consume_nudge(&mut store, &child)?;
        reply(&mut store, &child, &format!("Waiting ({round})."))?;
        let nudge = store.thread(&child)?.nudge.unwrap();
        assert_eq!(nudge.count, round);
        assert_eq!(nudge.due.is_some(), round < MAX_NUDGES, "{round}");
        assert_eq!(
            store.requests(&child, RequestState::Active)?.len(),
            usize::from(round < MAX_NUDGES),
            "{round}"
        );
    }
    let events = peers(&mut store, &parent)?;
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0]["kind"], "blocker");
    assert_eq!(
        events[0]["text"],
        format!(
            "Worker ({child}) idle with open task after 3 nudges: request from Chief of Staff ({id}): Drive PR #41 green. / PR #41: checks failed"
        )
    );
    assert_eq!(events[1]["kind"], "result");
    assert_eq!(events[1]["text"], "Waiting (3).");
    assert_eq!(
        store.thread(&child)?.nudge.unwrap().task,
        "PR #41: checks failed"
    );
    assert!(store.wake_nudges_due(FAR)?.is_empty());
    assert_eq!(
        store.thread(&child)?.delegation,
        Some(Delegation::ResultReady)
    );
    store.finish_delegation(&child, Some(&parent))?;
    Ok(())
}

#[test]
fn a_new_request_resets_the_count() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    request(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
        "Drive PR #41 green.",
    )?;
    pr(&mut store, &child, "pending")?;
    reply(&mut store, &child, "Waiting.")?;
    for _ in 0..2 {
        nudge_due(&mut store, &child)?;
        consume_nudge(&mut store, &child)?;
        reply(&mut store, &child, "Waiting.")?;
    }
    assert_eq!(store.thread(&child)?.nudge.unwrap().count, 2);
    store.take_peers(&parent, None)?;
    request(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
        "Fix the failing check first.",
    )?;
    reply(&mut store, &child, "Looking.")?;
    let nudge = store.thread(&child)?.nudge.unwrap();
    assert_eq!(nudge.count, 0);
    assert!(nudge.due.is_some());
    assert!(nudge.task.contains("Fix the failing check first."));
    assert_eq!(store.requests(&child, RequestState::Active)?.len(), 2);
    Ok(())
}

#[test]
fn persistent_threads_are_never_nudged_or_held() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    store.set_persistent(&child, Some(Persistence::new(600)))?;
    request(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
        "Drive PR #41 green.",
    )?;
    pr(&mut store, &child, "pending")?;
    reply(&mut store, &child, "Waiting.")?;
    let thread = store.thread(&child)?;
    assert!(thread.nudge.is_none());
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    assert_eq!(peers(&mut store, &parent)?.len(), 1);
    assert!(store.wake_nudges_due(FAR)?.is_empty());
    Ok(())
}

#[test]
fn after_minutes_zero_keeps_the_open_task_visible_but_disables_the_nudge() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    store.nudge_after_secs = 0;
    let (parent, child) = family(&mut store)?;
    request(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
        "Drive PR #41 green.",
    )?;
    pr(&mut store, &child, "pending")?;
    reply(&mut store, &child, "Waiting.")?;
    let nudge = store.thread(&child)?.nudge.unwrap();
    assert_eq!(nudge.task, "PR #41: checks pending");
    assert!(nudge.due.is_none());
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    let events = peers(&mut store, &parent)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["kind"], "result");
    assert!(store.wake_nudges_due(FAR)?.is_empty());
    Ok(())
}

#[test]
fn disabling_nudges_after_arming_prevents_dispatch() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store, "Worker")?;
    request(&mut store, &id, Caller::User, "Drive PR #41 green.")?;
    pr(&mut store, &id, "pending")?;
    reply(&mut store, &id, "Waiting.")?;
    nudge_due(&mut store, &id)?;
    store.nudge_after_secs = 0;
    assert!(store.wake_nudges_due(FAR)?.is_empty());
    assert!(store.queued(Some(&id))?.is_empty());
    Ok(())
}

#[tokio::test]
async fn disabling_nudges_clears_deadlines_durably_including_at_startup() -> Result<()> {
    for startup in [false, true] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let id = thread(&mut store, "Worker")?;
        request(&mut store, &id, Caller::User, "Drive PR #41 green.")?;
        pr(&mut store, &id, "pending")?;
        reply(&mut store, &id, "Waiting.")?;
        nudge_due(&mut store, &id)?;
        let mut expected = store.thread(&id)?.nudge.expect("armed nudge");
        assert!(expected.due.take().is_some());
        let mut config = Config::default();
        if startup {
            config.nudge.after_minutes = 0.0;
        }
        let state = State::new(
            Install {
                root: root.path().to_path_buf(),
                resource_dir: root.path().to_path_buf(),
                system_config_dir: root.path().to_path_buf(),
                version: "test".into(),
            },
            store,
            config,
            None,
        )?;
        {
            let mut store = state.store.lock();
            if !startup {
                store.set_nudge_after_secs(0)?;
            }
            assert_eq!(
                serde_json::to_value(store.thread(&id)?.nudge)?,
                serde_json::to_value(&expected)?,
            );
            assert!(store.wake_nudges_due(FAR)?.is_empty());
            assert!(store.queued(Some(&id))?.is_empty());
        }
        drop(state);
        let mut store = Store::open(root.path())?;
        assert!(
            store
                .thread(&id)?
                .nudge
                .expect("open task remains")
                .due
                .is_none()
        );
        store.set_nudge_after_secs(crate::config::Nudge::default().after_secs())?;
        assert!(store.wake_nudges_due(FAR)?.is_empty());
        assert!(store.queued(Some(&id))?.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn disabling_nudges_releases_held_requests_and_notifies_callers() -> Result<()> {
    for task in ["pr", "plan"] {
        for startup in [false, true] {
            let root = tempfile::tempdir()?;
            let mut store = Store::open(root.path())?;
            let (parent, child) = family(&mut store)?;
            let request_id = request(
                &mut store,
                &child,
                Caller::Thread {
                    thread: parent.clone(),
                },
                "Complete the task",
            )?;
            if task == "pr" {
                pr(&mut store, &child, "failed")?;
            } else {
                store.create_plan(&child, json!({"name":"Feature","overview":"Build it","plan":"# Steps","todos":[{"id":"a","content":"Implement feature","status":"in_progress"}]}))?;
            }
            reply(&mut store, &child, "Work remains")?;
            assert_eq!(store.requests(&child, RequestState::Active)?.len(), 1);
            assert!(peers(&mut store, &parent)?.is_empty());
            store.pause_queue(&parent)?;
            if startup {
                drop(store);
                store = Store::open(root.path())?;
            }
            let mut config = Config::default();
            if startup {
                config.nudge.after_minutes = 0.0;
            }
            let state = Arc::new(State::new(
                Install {
                    root: root.path().to_path_buf(),
                    resource_dir: root.path().to_path_buf(),
                    system_config_dir: root.path().to_path_buf(),
                    version: "test".into(),
                },
                store,
                config,
                None,
            )?);
            let events = Arc::new(UnlockedEvents {
                state: Arc::downgrade(&state),
                emitted: parking_lot::Mutex::new(Vec::new()),
            });
            let core = Core::new(state, events.clone(), Arc::new(NoopPlatform));
            crate::nudge::configure(&core, 0)?;
            let mut store = core.state.store.lock();
            assert!(store.requests(&child, RequestState::Active)?.is_empty());
            let result = peers(&mut store, &parent)?;
            assert_eq!(result.len(), 1);
            assert_eq!(result[0]["requestId"], request_id);
            assert_eq!(result[0]["kind"], "result");
            assert_eq!(
                store.thread(&child)?.delegation,
                Some(Delegation::ResultReady)
            );
            let open = store.thread(&child)?.nudge.expect("task remains visible");
            assert!(!open.task.is_empty());
            assert!(open.due.is_none());
            assert!(store.thread(&parent)?.queue_paused);
            assert!(events.emitted.lock().iter().any(|event| {
                event["threadId"] == parent && event["kind"] == "inbox" && event["pending"] == 1
            }));
            drop(store);
            let emitted = events.emitted.lock().len();
            crate::nudge::configure(&core, 0)?;
            assert_eq!(events.emitted.lock().len(), emitted);
            assert_eq!(peers(&mut core.state.store.lock(), &parent)?.len(), 1);
        }
    }
    Ok(())
}

#[test]
fn config_reload_without_runtime_releases_held_requests_and_starts_callers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let case =
        "nudge_tests::config_reload_without_runtime_releases_held_requests_and_starts_callers";
    if std::env::var("RIVER_PILOT_TEST_CONFIG_CASE").as_deref() != Ok(case) {
        fs_err::write(
            root.path().join("config.toml"),
            "keepAwake = false\n[nudge]\nafterMinutes = 0\n",
        )?;
        let mut command = std::process::Command::new(std::env::current_exe()?);
        river_pilot_harness::fixture::without_profile(&mut command);
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("RIVER_PILOT_CONFIG_") {
                command.env_remove(key);
            }
        }
        let output = command
            .args([case, "--exact", "--nocapture"])
            .env("RIVER_PILOT_TEST_CONFIG_CASE", case)
            .env("RIVER_PILOT_CONFIG_DIR", root.path())
            .env("RIVER_PILOT_TEST_MODE", "1")
            .output()?;
        anyhow::ensure!(
            output.status.success(),
            "{case}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        return Ok(());
    }

    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let request_id = request(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
        "Complete the task",
    )?;
    pr(&mut store, &child, "failed")?;
    reply(&mut store, &child, "Work remains")?;
    assert_eq!(store.requests(&child, RequestState::Active)?.len(), 1);
    assert!(peers(&mut store, &parent)?.is_empty());
    assert!(!store.thread(&parent)?.queue_paused);
    let state = Arc::new(State::new(
        Install {
            root: root.path().to_path_buf(),
            resource_dir: root.path().to_path_buf(),
            system_config_dir: root.path().to_path_buf(),
            version: "test".into(),
        },
        store,
        Config::default(),
        None,
    )?);
    let events = Arc::new(UnlockedEvents {
        state: Arc::downgrade(&state),
        emitted: parking_lot::Mutex::new(Vec::new()),
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let core = runtime.block_on(async { Core::new(state, events.clone(), Arc::new(NoopPlatform)) });
    let callback = core.clone();
    std::thread::Builder::new()
        .name("config-reload".into())
        .spawn(move || {
            assert!(tokio::runtime::Handle::try_current().is_err());
            crate::config::reload(&callback);
        })?
        .join()
        .expect("config reload must not require an ambient runtime");

    assert_eq!(core.state.config.lock().nudge.after_secs(), 0);
    assert!(!core.state.config.lock().keep_awake);
    let mut store = core.state.store.lock();
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    let result = peers(&mut store, &parent)?;
    assert_eq!(result.len(), 1);
    assert_eq!(result[0]["requestId"], request_id);
    assert_eq!(result[0]["kind"], "result");
    let caller = store.thread(&parent)?;
    assert_eq!(caller.status, Status::Running);
    assert!(caller.active_turn);
    assert!(!caller.queue_paused);
    assert!(store.thread(&child)?.nudge.unwrap().due.is_none());
    assert!(events.emitted.lock().iter().any(|event| {
        event["threadId"] == parent && event["kind"] == "inbox" && event["pending"] == 1
    }));
    Ok(())
}

#[test]
fn a_pr_record_change_while_idle_rereads_the_open_task() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    let id = request(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
        "Drive PR #41 green.",
    )?;
    pr(&mut store, &child, "pending")?;
    reply(&mut store, &child, "Waiting.")?;
    pr(&mut store, &child, "failed")?;
    let (thread, recipients) = store.refresh_open_task(&child)?.expect("task text changed");
    assert!(recipients.is_empty());
    assert!(
        thread
            .nudge
            .as_ref()
            .unwrap()
            .task
            .ends_with("PR #41: checks failed")
    );
    assert!(store.refresh_open_task(&child)?.is_none());
    pr(&mut store, &child, "passed")?;
    let (thread, recipients) = store.refresh_open_task(&child)?.expect("task closed");
    assert_eq!(recipients, vec![parent.clone()]);
    assert!(thread.nudge.is_none());
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    let events = peers(&mut store, &parent)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["requestId"], id);
    assert_eq!(events[0]["kind"], serde_json::to_value(PeerKind::Result)?);
    Ok(())
}

#[test]
fn a_pr_passing_while_a_decision_is_open_keeps_the_callers_request() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    request(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
        "Drive PR #41 green.",
    )?;
    pr(&mut store, &child, "pending")?;
    store.ask(
        &child,
        json!({"questions":[{"question":"Merge it once green?"}]}),
    )?;
    reply(&mut store, &child, "Asked whether to merge.")?;
    pr(&mut store, &child, "passed")?;
    if let Some((_, recipients)) = store.refresh_open_task(&child)? {
        assert!(recipients.is_empty());
    }
    assert_eq!(store.requests(&child, RequestState::Active)?.len(), 1);
    assert!(peers(&mut store, &parent)?.is_empty());
    Ok(())
}

#[test]
fn dismissing_a_decision_while_a_pr_is_pending_arms_the_nudge_again() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    request(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
        "Drive PR #41 green.",
    )?;
    pr(&mut store, &child, "pending")?;
    store.ask(
        &child,
        json!({"questions":[{"question":"Merge it once green?"}]}),
    )?;
    reply(&mut store, &child, "Asked whether to merge.")?;
    assert!(store.thread(&child)?.nudge.is_none());
    let need = store.needs_human(Some(&child))?.remove(0);
    store.set_need_dismissed(&child, &need.id, Some(&need.version), true)?;
    assert!(store.release_held(&child)?.is_empty());
    assert_eq!(store.requests(&child, RequestState::Active)?.len(), 1);
    let nudge = store.thread(&child)?.nudge.expect("nudge armed");
    assert!(
        nudge.task.ends_with("PR #41: checks pending"),
        "{}",
        nudge.task
    );
    assert!(nudge.due.is_some());
    Ok(())
}

pub(crate) struct UnlockedEvents {
    state: std::sync::Weak<State>,
    pub(crate) emitted: parking_lot::Mutex<Vec<Value>>,
}

pub(crate) fn core(root: &std::path::Path, store: Store) -> Result<(Core, Arc<UnlockedEvents>)> {
    let state = Arc::new(State::new(
        Install {
            root: root.into(),
            resource_dir: root.into(),
            system_config_dir: root.into(),
            version: "test".into(),
        },
        store,
        Config::default(),
        None,
    )?);
    let events = Arc::new(UnlockedEvents {
        state: Arc::downgrade(&state),
        emitted: parking_lot::Mutex::new(Vec::new()),
    });
    let core = Core::new(state, events.clone(), Arc::new(NoopPlatform));
    Ok((core, events))
}

impl Events for UnlockedEvents {
    fn emit(&self, _name: &str, payload: Value) -> Result<()> {
        let state = self.state.upgrade().expect("core state exists");
        anyhow::ensure!(
            state.store.try_lock().is_some(),
            "event emitted with store locked"
        );
        self.emitted.lock().push(payload);
        Ok(())
    }
}

#[tokio::test]
async fn pr_refresh_releases_store_before_emitting_and_waking_callers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    store.pause_queue(&parent)?;
    let id = request(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
        "Finish the PR.",
    )?;
    pr(&mut store, &child, "pending")?;
    reply(&mut store, &child, "Waiting.")?;
    let (core, _) = core(root.path(), store)?;
    crate::workflow::record_pr(
        &core,
        &child,
        json!({"id":PR,"url":PR,"number":41,"title":"Change 41","state":"OPEN","checks":"passed","mergedAt":null}),
    )?;
    let mut store = core.state.store.lock();
    assert!(store.thread(&child)?.nudge.is_none());
    assert!(store.requests(&child, RequestState::Active)?.is_empty());
    let events = peers(&mut store, &parent)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["requestId"], id);
    assert_eq!(events[0]["kind"], serde_json::to_value(PeerKind::Result)?);
    Ok(())
}

#[test]
fn state_lists_the_open_task() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (parent, child) = family(&mut store)?;
    store.set_delegate(&parent, true)?;
    request(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
        "Drive PR #41 green.",
    )?;
    pr(&mut store, &child, "pending")?;
    reply(&mut store, &child, "Waiting.")?;
    let state = store.state(&parent, Default::default())?;
    let threads = state["threads"].as_array().unwrap();
    let worker = threads.iter().find(|t| t["id"] == child).unwrap();
    assert!(
        worker["openTask"]
            .as_str()
            .unwrap()
            .ends_with("PR #41: checks pending")
    );
    let staff = threads.iter().find(|t| t["id"] == parent).unwrap();
    assert!(staff.get("openTask").is_none());
    Ok(())
}

fn git(path: &std::path::Path, args: &[&str]) -> Result<()> {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(path)
        .env("GIT_AUTHOR_NAME", "River Pilot Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "River Pilot Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
fn shared_parent_merge_does_not_hold_a_completed_child_request() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    fs_err::create_dir_all(&repo)?;
    git(&repo, &["init", "-q", "-b", "main"])?;
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"])?;
    git(&repo, &["checkout", "-q", "-b", "feature"])?;
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "feature"])?;
    git(&repo, &["checkout", "-q", "main"])?;
    git(&repo, &["merge", "--no-ff", "--no-commit", "feature"])?;
    assert!(crate::nudge::unfinished_merge(&repo));

    let mut store = Store::open(&root.path().join("data"))?;
    let (parent, child) = family(&mut store)?;
    for id in [&parent, &child] {
        let mut thread = store.thread(id)?;
        thread.cwd = repo.to_string_lossy().into_owned();
        store.save_thread(&thread)?;
    }
    pr(&mut store, &parent, "pending")?;
    store.create_plan(
        &parent,
        json!({"name":"Integration","overview":"Merge","plan":"# Merge","todos":[
            {"id":"merge","content":"Finish the merge","status":"in_progress"}
        ]}),
    )?;
    let request = request(
        &mut store,
        &child,
        Caller::Thread {
            thread: parent.clone(),
        },
        "Finish the assigned files; parent owns integration",
    )?;
    store.event(&json!({"kind":"item","threadId":child,"item":{"id":"final","threadId":child,"kind":"assistant","state":"complete","text":"Assigned files are ready."}}))?;
    store.event(&json!({"kind":"reply","threadId":child,"inputId":request,"itemId":"final"}))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    let thread = store.thread(&child)?;
    assert_eq!(thread.status, Status::Idle);
    assert!(thread.running_tools.is_empty());
    assert!(!store.unresolved_work(&child)?);
    assert!(store.pending_question(&child)?.is_none());
    let recorded = &store.details(&child)?["requests"][0];
    assert_eq!(recorded["completionReplyId"], "final");
    assert_eq!(recorded["state"], "completed");
    assert_eq!(thread.delegation, Some(Delegation::ResultReady));
    assert!(thread.nudge.is_none());
    assert_eq!(store.open_task_signals(&parent)?.len(), 3);
    let results = store.take_peers(&parent, None)?.0;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].request_id.as_deref(), Some(request.as_str()));
    store.finish_delegation(&child, Some(&parent))?;
    store.patch(json!({"id":parent,"placement":"retired"}))?;
    assert_eq!(store.open_task_signals(&child)?.len(), 1);
    store.patch(json!({"id":parent,"placement":"active"}))?;
    assert!(store.open_task_signals(&child)?.is_empty());

    let mut parent = store.thread(&parent)?;
    parent.cwd = root.path().to_string_lossy().into_owned();
    store.save_thread(&parent)?;
    assert_eq!(store.open_task_signals(&child)?.len(), 1);
    Ok(())
}

#[test]
fn idle_mid_merge_in_the_worktree_is_an_open_task() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    fs_err::create_dir_all(&repo)?;
    git(&repo, &["init", "-q", "-b", "main"])?;
    fs_err::write(repo.join("a.txt"), "base\n")?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "-q", "-m", "base"])?;
    git(&repo, &["checkout", "-q", "-b", "feature"])?;
    fs_err::write(repo.join("a.txt"), "feature\n")?;
    git(&repo, &["commit", "-q", "-am", "feature"])?;
    git(&repo, &["checkout", "-q", "main"])?;
    fs_err::write(repo.join("a.txt"), "main\n")?;
    git(&repo, &["commit", "-q", "-am", "main"])?;
    let worktree = root.path().join("worktree");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "merge",
            worktree.to_str().unwrap(),
            "main",
        ],
    )?;
    assert!(worktree.join(".git").is_file());

    let mut store = Store::open(&root.path().join("data"))?;
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Merger",
        Workspace {
            cwd: worktree.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    request(&mut store, &id, Caller::User, "Merge feature into main")?;
    reply(&mut store, &id, "Nothing to do yet.")?;
    assert!(store.thread(&id)?.nudge.is_none());

    assert!(git(&worktree, &["merge", "feature"]).is_err());
    assert!(crate::nudge::unfinished_merge(&worktree));
    request(&mut store, &id, Caller::User, "Resolve the conflict")?;
    reply(&mut store, &id, "Stopping here.")?;
    let nudge = store.thread(&id)?.nudge.expect("merge is an open task");
    assert_eq!(
        nudge.task,
        format!("worktree {} has an unfinished merge", worktree.display())
    );
    assert!(nudge.due.is_some());

    git(&worktree, &["merge", "--abort"])?;
    assert!(!crate::nudge::unfinished_merge(&worktree));
    request(&mut store, &id, Caller::User, "Try again")?;
    reply(&mut store, &id, "Aborted the merge.")?;
    assert!(store.thread(&id)?.nudge.is_none());
    assert!(!crate::nudge::unfinished_merge(root.path()));
    Ok(())
}

#[test]
fn a_turn_ending_with_an_open_request_and_nothing_pending_tells_the_caller_it_stalled() -> Result<()>
{
    for case in ["stalled", "sleep", "question", "queued", "no_open_task"] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let (parent, child) = if case == "sleep" {
            let parent = thread(&mut store, "Chief of Staff")?;
            let child = thread(&mut store, "Worker")?;
            let warp = store.create_warp("Pair")?;
            store.assign_warp(&parent, Some(&warp.id))?;
            store.assign_warp(&child, Some(&warp.id))?;
            (parent, child)
        } else {
            family(&mut store)?
        };
        let watcher = thread(&mut store, "Watcher")?;
        store.subscribe(&watcher, WatchScope::Thread, Some(&child))?;
        request(
            &mut store,
            &child,
            Caller::Thread {
                thread: parent.clone(),
            },
            "Drive PR #41 green and report.",
        )?;
        if case != "no_open_task" {
            pr(&mut store, &child, "pending")?;
        }
        match case {
            "sleep" => {
                store.sleep_thread(&child, FAR, "Check CI", true)?;
            }
            "question" => {
                store.ask_question(
                    &child,
                    json!({"questions":[{"question":"Merge over the flaky check?"}]}),
                )?;
            }
            "queued" => {
                store.enqueue(&child, "Also update the docs".into(), vec![], vec![])?;
            }
            _ => {}
        }
        let previous = store.thread(&child)?.status;
        reply(&mut store, &child, "Waiting on CI.")?;
        let idle = RuntimeEvent::Status {
            status: Status::Idle,
            turn: false,
            failed_on: None,
        };
        let stalled = |digests: Vec<(String, crate::delegation::PeerEvent)>| {
            digests
                .into_iter()
                .filter(|(_, event)| {
                    event.kind == PeerKind::Watch && event.text.contains("stalled")
                })
                .map(|(recipient, _)| recipient)
                .collect::<Vec<_>>()
        };
        let mut expected = vec![parent.clone(), watcher.clone()];
        expected.sort();
        let digests = stalled(store.watch_event(&child, previous, &idle)?);
        if case == "stalled" {
            assert_eq!(digests, expected, "{case}");
            assert!(
                stalled(store.watch_event(&child, Status::Idle, &idle)?).is_empty(),
                "one digest per stall"
            );
        } else {
            assert!(digests.is_empty(), "{case}: {digests:?}");
        }
    }
    Ok(())
}

/// The unfinished-merge signal is read under the store lock, where no
/// program may start: it reads `MERGE_HEAD` and runs no git, which could
/// hang there (an fsmonitor hook, say) and hold every other user of the
/// store, the daemon's stop included. Here through the lock, as the daemon
/// reads it: a git started there panics in a test build.
#[test]
fn the_merge_signal_starts_no_program_under_the_store_lock() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    fs_err::create_dir_all(&repo)?;
    git(&repo, &["init", "-q", "-b", "main"])?;
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"])?;
    git(&repo, &["checkout", "-q", "-b", "feature"])?;
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "feature"])?;
    git(&repo, &["checkout", "-q", "main"])?;
    git(&repo, &["merge", "--no-ff", "--no-commit", "feature"])?;

    let lock = crate::store_lock::StoreLock::new(Store::open(&root.path().join("data"))?)?;
    let mut store = lock.lock();
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Merger",
        Workspace {
            cwd: repo.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    request(&mut store, &id, Caller::User, "Merge feature into main")?;
    reply(&mut store, &id, "Stopping here.")?;
    let nudge = store.thread(&id)?.nudge.expect("merge is an open task");
    assert_eq!(
        nudge.task,
        format!("worktree {} has an unfinished merge", repo.display())
    );
    Ok(())
}
