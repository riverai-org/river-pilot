use std::{future::Future, sync::Arc, time::Duration};

use anyhow::Result;
use river_pilot_harness::{Approval, Class};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use crate::{
    action::{Action, Actor, dispatch, permitted},
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    delegation::Authority,
    model::{ApprovalRule, Request, Status, Thread, Workspace},
    store::Store,
};

struct Quiet;

impl Events for Quiet {
    fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
        Ok(())
    }
}

fn core(root: &std::path::Path) -> Result<Core> {
    let install = Install {
        root: root.to_owned(),
        resource_dir: root.to_owned(),
        system_config_dir: root.to_owned(),
        version: "test".to_owned(),
    };
    let state = Arc::new(State::new(
        install,
        Store::open(root)?,
        Config::default(),
        None,
    )?);
    Ok(Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform)))
}

fn thread(core: &Core, root: &std::path::Path) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    let mut store = core.state.store.lock();
    store.create(
        &id,
        "Thread",
        Workspace {
            cwd: root.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    // An approval waits only while a turn runs.
    let mut row = store.thread(&id)?;
    row.status = Status::Running;
    store.save_thread(&row)?;
    Ok(id)
}

/// A tool call of `class` that the policy holds, in a running `thread`;
/// resolves to whether it may run.
fn call(core: &Core, thread: &str, name: &str, class: Class) -> JoinHandle<bool> {
    let core = core.clone();
    let thread = thread.to_owned();
    let request = Approval {
        id: name.to_owned(),
        call_id: format!("call-{name}"),
        tool: "bash".to_owned(),
        arguments: json!({"command": "true"}),
        class,
    };
    let epoch = core.state.agent.kill_epoch(&thread);
    tokio::spawn(async move {
        crate::agent::with_session_for_test(&thread, epoch, async {
            core.state
                .agent
                .tool_approval(&core, &thread, request)
                .await
        })
        .await
    })
}

/// The pending approval item `request` of `thread`, once the call asks.
async fn asked(core: &Core, thread: &str, request: &str) -> Value {
    for _ in 0..2000 {
        let item = {
            let store = core.state.store.lock();
            crate::store::rows(
                &store.conn,
                "SELECT body FROM items WHERE thread_id=?1 AND json_extract(body,'$.id')=?2 AND json_extract(body,'$.state')='pending'",
                [thread, request],
            )
            .unwrap()
            .pop()
        };
        if let Some(item) = item {
            return item;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("{request} never asked");
}

async fn settled(call: JoinHandle<bool>) -> bool {
    tokio::time::timeout(Duration::from_secs(10), call)
        .await
        .expect("the call was answered")
        .unwrap()
}

fn allowed(core: &Core, thread: &str) -> Vec<ApprovalRule> {
    core.state.store.lock().thread(thread).unwrap().allowed
}

fn approve(thread: &str, request: &str, for_thread: bool) -> Action {
    Action::Approve {
        id: thread.to_owned(),
        request: request.to_owned(),
        allow: true,
        answers: Default::default(),
        for_thread,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn allowing_for_the_thread_covers_that_rule_in_that_thread_and_nothing_else() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let here = thread(&core, root.path())?;
    let elsewhere = thread(&core, root.path())?;

    let first = call(&core, &here, "one", Class::Shell);
    let item = asked(&core, &here, &format!("{here}:one")).await;
    assert_eq!(item["request"]["reason"], "shell");
    let queued = call(&core, &here, "two", Class::Shell);
    asked(&core, &here, &format!("{here}:two")).await;
    let edit = call(&core, &here, "edit", Class::Edit);
    let item = asked(&core, &here, &format!("{here}:edit")).await;
    assert_eq!(item["request"]["reason"], "edits");
    let other = call(&core, &elsewhere, "other", Class::Shell);
    asked(&core, &elsewhere, &format!("{elsewhere}:other")).await;

    dispatch(
        &core,
        Actor::User,
        approve(&here, &format!("{here}:one"), true),
    )
    .await?;
    assert!(settled(first).await);
    assert!(
        settled(queued).await,
        "a command already waiting in the thread runs too"
    );
    assert_eq!(allowed(&core, &here), [ApprovalRule::Shell]);
    assert!(
        allowed(&core, &elsewhere).is_empty(),
        "another thread holds nothing"
    );
    assert!(
        settled(call(&core, &here, "three", Class::Shell)).await,
        "the thread's next command does not ask"
    );

    // An edit in the same thread and a command in another thread still wait.
    assert_eq!(
        core.state.agent.grantable(&here, &format!("{here}:edit"))?,
        ApprovalRule::Edits
    );
    let later = call(&core, &here, "later-edit", Class::Edit);
    asked(&core, &here, &format!("{here}:later-edit")).await;
    let again = call(&core, &elsewhere, "again", Class::Shell);
    asked(&core, &elsewhere, &format!("{elsewhere}:again")).await;

    // Taking it back makes the thread ask again.
    dispatch(
        &core,
        Actor::User,
        Action::RevokeGrant {
            id: here.clone(),
            rule: ApprovalRule::Shell,
        },
    )
    .await?;
    assert!(allowed(&core, &here).is_empty());
    let after = call(&core, &here, "after", Class::Shell);
    asked(&core, &here, &format!("{here}:after")).await;

    for pending in [edit, other, later, again, after] {
        pending.abort();
    }
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_needs_the_threads_own_pending_request_for_a_rule_that_allows_one() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let here = thread(&core, root.path())?;
    let elsewhere = thread(&core, root.path())?;

    let pending = call(&core, &here, "one", Class::Shell);
    let request = format!("{here}:one");
    asked(&core, &here, &request).await;
    // Another thread's request grants nothing to the thread the action names.
    assert!(
        dispatch(&core, Actor::User, approve(&elsewhere, &request, true))
            .await
            .is_err()
    );
    // Nor does a request that is not pending.
    assert!(
        dispatch(
            &core,
            Actor::User,
            approve(&here, &format!("{here}:none"), true)
        )
        .await
        .is_err()
    );
    // A request no rule covers is allowed once at a time.
    let message = {
        let core = core.clone();
        let here = here.clone();
        let epoch = core.state.agent.kill_epoch(&here);
        tokio::spawn(async move {
            crate::agent::with_session_for_test(&here, epoch, async {
                core.state
                    .agent
                    .approval(&core, &here, "ask-1", "an ask".to_owned(), None)
                    .await
            })
            .await
        })
    };
    let ask = format!("{here}:ask-1");
    assert!(
        asked(&core, &here, &ask).await["request"]
            .get("reason")
            .is_none()
    );
    assert!(
        dispatch(&core, Actor::User, approve(&here, &ask, true))
            .await
            .is_err()
    );
    assert!(allowed(&core, &here).is_empty());
    assert!(allowed(&core, &elsewhere).is_empty());
    // Each refused request still waits for its own answer.
    dispatch(&core, Actor::User, approve(&here, &request, false)).await?;
    dispatch(&core, Actor::User, approve(&here, &ask, false)).await?;
    assert!(settled(pending).await);
    assert!(settled(message).await);
    assert!(
        allowed(&core, &here).is_empty(),
        "allow once grants nothing"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn only_the_user_allows_for_a_thread() {
    let grant = approve("t", "t:r", true);
    let revoke = Action::RevokeGrant {
        id: "t".into(),
        rule: ApprovalRule::Shell,
    };
    for action in [&grant, &revoke] {
        assert!(permitted(&Actor::User, action));
        assert!(permitted(&Actor::Peer("host".into()), action));
        assert!(!permitted(&Actor::RemoteControl, action));
        assert!(!permitted(&Actor::Agent("t".into()), action));
        for authority in [
            Authority::ActsForUser,
            Authority::Parent,
            Authority::Captain,
        ] {
            let actor = Actor::OnBehalf {
                agent: "chief".into(),
                authority,
            };
            assert!(!permitted(&actor, action), "{authority:?}");
        }
    }
    assert!(permitted(
        &Actor::RemoteControl,
        &approve("t", "t:r", false)
    ));
}

#[test]
fn a_grant_ends_with_the_thread_and_never_reaches_a_fork() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let workspace = Workspace {
        cwd: root.path().to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let id = uuid::Uuid::new_v4().to_string();
    store.create(&id, "Thread", workspace)?;
    store.patch(json!({"id": id, "instructions": "Keep this thread"}))?;
    store.set_allowed(&id, ApprovalRule::Edits, true)?;
    let held = store.set_allowed(&id, ApprovalRule::Edits, true)?;
    assert_eq!(held.allowed, [ApprovalRule::Edits], "a repeat adds nothing");

    let fork = store.fork(&id, None)?;
    assert!(fork.allowed.is_empty(), "a fork asks for itself");
    assert_eq!(store.thread(&id)?.allowed, [ApprovalRule::Edits]);

    let retired = store.patch(json!({"id": id, "placement": "retired"}))?;
    assert!(retired.allowed.is_empty());
    assert!(store.set_allowed(&id, ApprovalRule::Edits, true).is_err());
    let restored = store.patch(json!({"id": id, "placement": "active"}))?;
    assert!(restored.allowed.is_empty(), "a restored thread asks again");
    Ok(())
}

/// Either side of a link may be the older one.
#[test]
fn older_and_newer_daemons_read_each_others_approvals() -> Result<()> {
    // A window or daemon from before sends no `for_thread`; one that allows
    // once writes the bytes it always did.
    let plain: Action =
        serde_json::from_value(json!({"action":"approve","id":"t","request":"r","allow":true}))?;
    assert!(matches!(
        plain,
        Action::Approve {
            for_thread: false,
            ..
        }
    ));
    assert_eq!(
        serde_json::to_value(approve("t", "r", false))?,
        json!({"action":"approve","id":"t","request":"r","allow":true,"answers":{}})
    );
    // Only a daemon that says it knows `for_thread` is sent it.
    let request = |action| crate::session::Request::Act { action };
    assert_eq!(request(approve("t", "r", false)).requires(), None);
    assert_eq!(
        request(approve("t", "r", true)).requires(),
        Some(crate::link::APPROVE_FOR_THREAD)
    );
    assert_eq!(
        request(Action::RevokeGrant {
            id: "t".into(),
            rule: ApprovalRule::Edits
        })
        .requires(),
        Some(crate::link::APPROVE_FOR_THREAD)
    );
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::APPROVE_FOR_THREAD));

    // A stored approval from before has no reason; a rule from a newer
    // daemon reads as none here and allows nothing.
    let old: Request = serde_json::from_value(json!({"id":"r","question":false,"questions":[]}))?;
    assert_eq!(old.reason, None);
    assert!(serde_json::to_value(&old)?.get("reason").is_none());
    let newer: Request =
        serde_json::from_value(json!({"id":"r","question":false,"reason":"network"}))?;
    assert_eq!(newer.reason, None);

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = uuid::Uuid::new_v4().to_string();
    let row = serde_json::to_value(store.create(
        &id,
        "Thread",
        Workspace {
            cwd: root.path().to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?)?;
    assert!(
        row.get("allowed").is_none(),
        "a thread with no grant writes the row it always did"
    );
    let mut written = row;
    written["allowed"] = json!(["shell", "network"]);
    let read: Thread = serde_json::from_value(written)?;
    assert_eq!(read.allowed, [ApprovalRule::Shell]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approval_registered_after_its_threads_grant_is_answered_at_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let here = thread(&core, root.path())?;
    // The caller checked before the grant was saved; the grant and its sweep of
    // pending approvals then finish before this approval is registered.
    {
        let store = core.state.store.lock();
        let mut row = store.thread(&here)?;
        row.allowed.push(ApprovalRule::Shell);
        store.save_thread(&row)?;
    }
    core.state.agent.allow_pending(&here, ApprovalRule::Shell);
    let epoch = core.state.agent.kill_epoch(&here);
    let answered = tokio::time::timeout(
        Duration::from_secs(10),
        crate::agent::with_session_for_test(
            &here,
            epoch,
            core.state.agent.approval(
                &core,
                &here,
                "late",
                "bash\ntrue".to_owned(),
                Some(ApprovalRule::Shell),
            ),
        ),
    )
    .await
    .expect("the approval did not wait for another answer");
    assert!(answered);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approval_declined_before_its_grant_saves_no_grant() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let here = thread(&core, root.path())?;
    let pending = call(&core, &here, "one", Class::Shell);
    let request = format!("{here}:one");
    asked(&core, &here, &request).await;
    // The decline lands first; allowing it for the thread then fails whole.
    core.state.agent.approve(&request, false)?;
    assert!(
        dispatch(&core, Actor::User, approve(&here, &request, true))
            .await
            .is_err()
    );
    assert!(!settled(pending).await);
    assert!(
        allowed(&core, &here).is_empty(),
        "no grant without its approval"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claimed_approval_waits_for_its_grant_and_nothing_else_answers_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let here = thread(&core, root.path())?;
    let pending = call(&core, &here, "one", Class::Shell);
    let request = format!("{here}:one");
    asked(&core, &here, &request).await;
    let waiting = call(&core, &here, "two", Class::Shell);
    asked(&core, &here, &format!("{here}:two")).await;
    // While the grant is saved, a decline finds the approval claimed, and the
    // thread still waits on the user.
    let thread = core
        .state
        .agent
        .approve_for_thread(&core, &here, &request, |store, rule| {
            assert!(core.state.agent.approve(&request, false).is_err());
            assert!(core.state.agent.awaits_approval(&here));
            store.set_allowed(&here, rule, true)
        })?;
    assert_eq!(thread.allowed, [ApprovalRule::Shell]);
    assert!(settled(pending).await, "the grant and the call agree");
    assert!(
        settled(waiting).await,
        "what already waits under the rule runs too"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// Polls `ask` once, here; true once it waits for its answer.
fn waits<F: std::future::Future>(ask: std::pin::Pin<&mut F>) -> bool {
    ask.poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
        .is_pending()
}

/// A tool call's approval in `thread`, polled here until it waits for its
/// answer, so dropping it ends the request at once, as Stop or Kill ending
/// the turn drops it.
fn asking<'a>(
    core: &'a Core,
    thread: &'a str,
    name: &'a str,
) -> std::pin::Pin<Box<impl std::future::Future<Output = bool> + 'a>> {
    let epoch = core.state.agent.kill_epoch(thread);
    let mut ask = Box::pin(crate::agent::with_session_for_test(
        thread,
        epoch,
        core.state.agent.approval(
            core,
            thread,
            name,
            "bash\ntrue".to_owned(),
            Some(ApprovalRule::Shell),
        ),
    ));
    assert!(waits(ask.as_mut()));
    ask
}

/// No approval of `thread` is left claimed or waiting, and `request` can be
/// neither claimed nor answered again.
fn settled_whole(core: &Core, thread: &str, request: &str) {
    assert!(!core.state.agent.awaits_approval(thread));
    assert!(core.state.agent.grantable(thread, request).is_err());
    assert!(core.state.agent.approve(request, false).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_that_ends_while_its_grant_is_saved_is_all_or_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let here = thread(&core, root.path())?;

    // The request ends before the grant is stored: nothing is stored, and the
    // approval is declined.
    let request = format!("{here}:one");
    let mut ending = Some(asking(&core, &here, "one"));
    let saved: Result<()> = core
        .state
        .agent
        .approve_for_thread(&core, &here, &request, |_, _| {
            drop(ending.take());
            anyhow::bail!("the turn ended before the grant was written")
        });
    assert!(saved.is_err());
    assert!(
        allowed(&core, &here).is_empty(),
        "no grant without its request"
    );
    settled_whole(&core, &here, &request);

    // The grant is stored before the end is seen: it stands, as the user
    // allowed it, and the ended call never runs.
    let request = format!("{here}:two");
    let mut ending = Some(asking(&core, &here, "two"));
    let thread = core
        .state
        .agent
        .approve_for_thread(&core, &here, &request, |store, rule| {
            drop(ending.take());
            store.set_allowed(&here, rule, true)
        })?;
    assert_eq!(thread.allowed, [ApprovalRule::Shell]);
    assert_eq!(allowed(&core, &here), [ApprovalRule::Shell]);
    settled_whole(&core, &here, &request);

    // A request that ended before it was claimed is refused whole.
    let elsewhere = self::thread(&core, root.path())?;
    let request = format!("{elsewhere}:late");
    drop(asking(&core, &elsewhere, "late"));
    assert!(
        dispatch(&core, Actor::User, approve(&elsewhere, &request, true))
            .await
            .is_err()
    );
    assert!(allowed(&core, &elsewhere).is_empty());
    assert!(!core.state.agent.awaits_approval(&elsewhere));
    assert!(core.state.agent.grantable(&elsewhere, &request).is_err());
    core.state.agent.shutdown();
    Ok(())
}

/// Runs `approve_for_thread` with a `persist` that panics, and passes the
/// panic on.
fn panicking(
    core: &Core,
    thread: &str,
    request: &str,
    persist: impl FnOnce(&mut Store, ApprovalRule),
) {
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        core.state
            .agent
            .approve_for_thread(core, thread, request, |store, rule| -> Result<()> {
                persist(store, rule);
                panic!("the save panicked")
            })
    }));
    assert!(unwound.is_err(), "the panic goes on");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_save_that_panics_settles_its_claim_like_a_failure() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;

    // Before storing anything: pending again, so the user can answer it
    // either way.
    let here = thread(&core, root.path())?;
    let pending = call(&core, &here, "one", Class::Shell);
    let request = format!("{here}:one");
    asked(&core, &here, &request).await;
    panicking(&core, &here, &request, |_, _| {});
    assert!(core.state.agent.awaits_approval(&here));
    assert_eq!(
        core.state.agent.grantable(&here, &request)?,
        ApprovalRule::Shell
    );
    core.state.agent.approve(&request, false)?;
    assert!(!settled(pending).await);
    assert!(allowed(&core, &here).is_empty());

    // After storing the rule: allowed, with what else waits under it.
    let stored = thread(&core, root.path())?;
    let first = call(&core, &stored, "one", Class::Shell);
    let one = format!("{stored}:one");
    asked(&core, &stored, &one).await;
    let second = call(&core, &stored, "two", Class::Shell);
    asked(&core, &stored, &format!("{stored}:two")).await;
    panicking(&core, &stored, &one, |store, rule| {
        store.set_allowed(&stored, rule, true).unwrap();
    });
    assert_eq!(allowed(&core, &stored), [ApprovalRule::Shell]);
    assert!(settled(first).await, "a stored grant and its call agree");
    assert!(settled(second).await);
    settled_whole(&core, &stored, &one);

    // After the request ended: declined and gone, nothing stored.
    let ended = thread(&core, root.path())?;
    let request = format!("{ended}:one");
    let mut ending = Some(asking(&core, &ended, "one"));
    panicking(&core, &ended, &request, |_, _| drop(ending.take()));
    assert!(allowed(&core, &ended).is_empty());
    settled_whole(&core, &ended, &request);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claim_settles_only_the_approval_it_claimed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let here = thread(&core, root.path())?;
    let request = format!("{here}:one");
    let mut first = asking(&core, &here, "one");
    std::thread::scope(|scope| -> Result<()> {
        let mut second = None;
        let thread =
            core.state
                .agent
                .approve_for_thread(&core, &here, &request, |store, rule| {
                    // Another approval registers under the same id while the
                    // first is claimed; it waits for the store to check grants.
                    second = Some(scope.spawn(|| {
                        // An edit, which the thread's command grant does not cover.
                        let epoch = core.state.agent.kill_epoch(&here);
                        let mut ask = Box::pin(crate::agent::with_session_for_test(
                            &here,
                            epoch,
                            core.state.agent.approval(
                                &core,
                                &here,
                                "one",
                                "edit_file\n{}".to_owned(),
                                Some(ApprovalRule::Edits),
                            ),
                        ));
                        ask.as_mut()
                            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                    }));
                    let deadline = std::time::Instant::now() + Duration::from_secs(10);
                    while core.state.agent.grantable(&here, &request).is_err() {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "the second approval never registered"
                        );
                        std::thread::yield_now();
                    }
                    store.set_allowed(&here, rule, true)
                })?;
        assert_eq!(thread.allowed, [ApprovalRule::Shell]);
        // The second is not taken for the first: nothing answers it, as the
        // grant does not cover it.
        let second = second.expect("spawned").join().expect("joined");
        assert_eq!(second, std::task::Poll::Pending);
        Ok(())
    })?;
    // The first lost its answer when the second replaced it, so it never runs.
    assert_eq!(
        first
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop())),
        std::task::Poll::Ready(false)
    );
    // The second's call went with its thread; nothing of the first remains.
    assert!(!core.state.agent.awaits_approval(&here));
    assert_eq!(allowed(&core, &here), [ApprovalRule::Shell]);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_that_cannot_be_saved_leaves_its_approval_pending_and_waiting() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let here = thread(&core, root.path())?;
    let pending = call(&core, &here, "one", Class::Shell);
    let request = format!("{here}:one");
    asked(&core, &here, &request).await;
    let saved: Result<()> = core
        .state
        .agent
        .approve_for_thread(&core, &here, &request, |_, _| {
            anyhow::bail!("the disk is full")
        });
    assert!(saved.is_err());
    assert!(allowed(&core, &here).is_empty());
    // Still unanswered, and still holding the thread, so the user can answer it
    // either way.
    assert!(core.state.agent.awaits_approval(&here));
    assert_eq!(
        core.state.agent.grantable(&here, &request)?,
        ApprovalRule::Shell
    );
    core.state.agent.approve(&request, false)?;
    assert!(!settled(pending).await);
    assert!(allowed(&core, &here).is_empty());
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approval_another_grant_answered_cannot_be_claimed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let here = thread(&core, root.path())?;
    let first = call(&core, &here, "one", Class::Shell);
    let one = format!("{here}:one");
    asked(&core, &here, &one).await;
    let second = call(&core, &here, "two", Class::Shell);
    let two = format!("{here}:two");
    asked(&core, &here, &two).await;
    // The second approval's grant is saved first; its sweep allows the first.
    dispatch(&core, Actor::User, approve(&here, &two, true)).await?;
    assert!(settled(second).await);
    assert!(settled(first).await);
    let saved = core
        .state
        .agent
        .approve_for_thread(&core, &here, &one, |store, rule| {
            store.set_allowed(&here, rule, true)
        });
    assert!(saved.is_err(), "it was already answered");
    assert_eq!(allowed(&core, &here), [ApprovalRule::Shell]);
    assert!(!core.state.agent.awaits_approval(&here));
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_saved_before_its_save_reports_failure_still_allows_its_approval() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let here = thread(&core, root.path())?;
    let pending = call(&core, &here, "one", Class::Shell);
    let request = format!("{here}:one");
    asked(&core, &here, &request).await;
    // The thread row is written, then a later write fails, as a journal
    // entry after `set_allowed` saves the row could.
    let saved: Result<()> =
        core.state
            .agent
            .approve_for_thread(&core, &here, &request, |store, rule| {
                store.set_allowed(&here, rule, true)?;
                anyhow::bail!("the journal could not be written")
            });
    assert!(saved.is_err());
    assert_eq!(allowed(&core, &here), [ApprovalRule::Shell]);
    assert!(settled(pending).await, "a saved grant and its call agree");
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blanket_thread_grants_never_bypass_restricted_edits_or_other_one_time_classes()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let here = thread(&core, root.path())?;

    // Grant both blanket Edits and Shell permissions to the thread.
    {
        let mut store = core.state.store.lock();
        store.set_allowed(&here, ApprovalRule::Edits, true)?;
        store.set_allowed(&here, ApprovalRule::Shell, true)?;
    }

    // Normal Edit and Shell calls are bypassed by the grants.
    assert!(settled(call(&core, &here, "ok-edit", Class::Edit)).await);
    assert!(settled(call(&core, &here, "ok-shell", Class::Shell)).await);

    // RestrictedEdit, External, RemoteSpawn, and SensitiveRead MUST still prompt
    // and MUST NOT be grantable for the rest of the thread.
    for (name, class, expected_reason) in [
        ("restricted", Class::RestrictedEdit, "restricted_edit"),
        ("external", Class::External, "external"),
        ("remote", Class::RemoteSpawn, "remote_spawn"),
        ("sensitive-read", Class::SensitiveRead, "sensitive_read"),
    ] {
        let pending = call(&core, &here, name, class);
        let request = format!("{here}:{name}");
        let item = asked(&core, &here, &request).await;
        assert_eq!(item["request"]["reason"], expected_reason, "{name}");
        // Attempting to allow for the thread must be rejected.
        assert!(
            dispatch(&core, Actor::User, approve(&here, &request, true))
                .await
                .is_err(),
            "{name} must not be thread-grantable"
        );
        // One-time decline works cleanly.
        dispatch(
            &core,
            Actor::User,
            Action::Approve {
                id: here.clone(),
                request,
                allow: false,
                answers: Default::default(),
                for_thread: false,
            },
        )
        .await?;
        assert!(!settled(pending).await, "{name}");
    }

    assert_eq!(
        allowed(&core, &here),
        [ApprovalRule::Edits, ApprovalRule::Shell]
    );
    core.state.agent.shutdown();
    Ok(())
}

fn idle_thread(core: &Core, root: &std::path::Path) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &id,
        "Idle Thread",
        Workspace {
            cwd: root.to_string_lossy().into_owned(),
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn approval_resolution_write_failure_does_not_deadlock_store() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let here = idle_thread(&core, root.path())?;

    let waiter = {
        let core = core.clone();
        let tid = here.clone();
        tokio::spawn(async move {
            core.state
                .agent
                .approval(&core, &tid, "fail-write", "Approve write".into(), None)
                .await
        })
    };
    let request = format!("{here}:fail-write");
    asked(&core, &here, &request).await;

    // Hold the thread so `errors::internal -> to_agent` posts its error peer
    // event under `store.lock()` without waking a model turn, letting us assert
    // both the atomic rollback and the deadlock-free `to_agent` delivery.
    {
        let store = core.state.store.lock();
        let mut row = store.thread(&here)?;
        row.placement = crate::model::Placement::Backlog;
        row.hold = "paused".into();
        store.save_thread(&row)?;
    }

    // Inject a SQLite write failure on approval resolution.
    core.state.store.lock().conn.execute_batch(
        "CREATE TRIGGER fail_approval_resolve
         BEFORE UPDATE ON items
         WHEN json_extract(NEW.body,'$.kind')='approval'
           AND json_extract(NEW.body,'$.state')='resolved'
         BEGIN
             SELECT RAISE(ABORT, 'injected resolution failure');
         END;",
    )?;

    core.state.agent.approve_in(&here, &request, true)?;
    assert!(settled(waiter).await);

    // Proves finish_approval released core.state.store.lock() before reporting
    // the error via errors::internal -> to_agent (no self-deadlock on the store
    // mutex) AND that the failed finish_approval transaction rolled back cleanly.
    let (status, still_pending, error_posted) =
        tokio::time::timeout(Duration::from_secs(2), async {
            let store = core.state.store.lock();
            Ok::<_, anyhow::Error>((
                store.thread(&here)?.status,
                store.pending_approval(&here)?.is_some(),
                store.has_pending_peers(&here)?,
            ))
        })
        .await
        .expect("store lock must not deadlock after finish_approval persistence error")?;
    assert_eq!(status, Status::Idle);
    assert!(still_pending, "failed atomic settlement must roll back");
    assert!(
        error_posted,
        "errors::internal must have delivered via to_agent after releasing store.lock()"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unrecorded_waiter_under_concurrent_grant_restores_running() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;

    // Sub-case A: In-turn waiter B takes the Granted fast-path after recorded waiter A exits.
    let here = thread(&core, root.path())?;
    let epoch = core.state.agent.kill_epoch(&here);
    let waiter_a = {
        let core = core.clone();
        let tid = here.clone();
        tokio::spawn(async move {
            crate::agent::with_session_for_test(&tid, epoch, async {
                core.state
                    .agent
                    .approval(
                        &core,
                        &tid,
                        "a",
                        "bash\necho a".into(),
                        Some(ApprovalRule::Shell),
                    )
                    .await
            })
            .await
        })
    };
    let req_a = format!("{here}:a");
    asked(&core, &here, &req_a).await;

    let (b_entered_tx, b_entered_rx) = std::sync::mpsc::channel();
    let (b_release_tx, b_release_rx) = std::sync::mpsc::channel();
    crate::agent::gate_hook::install(
        &here,
        "approval-before-record",
        Box::new(move || {
            let _ = b_entered_tx.send(());
            let _ = b_release_rx.recv();
        }),
    );
    let waiter_b = {
        let core = core.clone();
        let tid = here.clone();
        tokio::spawn(async move {
            crate::agent::with_session_for_test(&tid, epoch, async {
                core.state
                    .agent
                    .approval(
                        &core,
                        &tid,
                        "b",
                        "bash\necho b".into(),
                        Some(ApprovalRule::Shell),
                    )
                    .await
            })
            .await
        })
    };
    tokio::task::spawn_blocking(move || b_entered_rx.recv_timeout(Duration::from_secs(5)))
        .await??;

    // Save standing Shell grant and answer both pending waiters.
    dispatch(&core, Actor::User, approve(&here, &req_a, true)).await?;
    assert!(settled(waiter_a).await);
    // While B is still paused unrecorded, the in-turn thread stays Waiting.
    assert_eq!(
        core.state.store.lock().thread(&here)?.status,
        Status::Waiting
    );

    // Release B: it hits the Granted fast-path (or AlreadyAnswered) and MUST restore Running.
    let _ = b_release_tx.send(());
    assert!(settled(waiter_b).await);
    assert_eq!(
        core.state.store.lock().thread(&here)?.status,
        Status::Running,
        "unrecorded in-turn waiter exiting last under a standing grant must restore Running"
    );

    // Sub-case B: B is aborted at an async `.await` BEFORE record_or_grant_approval
    // runs (genuinely unrecorded, recorded == false) after A finished -> async Drop
    // restores Running and B's item is never written to SQLite.
    let here_drop = thread(&core, root.path())?;
    let drop_epoch = core.state.agent.kill_epoch(&here_drop);
    let waiter_a = {
        let core = core.clone();
        let tid = here_drop.clone();
        tokio::spawn(async move {
            crate::agent::with_session_for_test(&tid, drop_epoch, async {
                core.state
                    .agent
                    .approval(&core, &tid, "a", "Gate A".into(), None)
                    .await
            })
            .await
        })
    };
    let req_a = format!("{here_drop}:a");
    asked(&core, &here_drop, &req_a).await;

    let (b_entered_tx, b_entered_rx) = tokio::sync::oneshot::channel();
    let (_b_release_tx, b_release_rx) = tokio::sync::oneshot::channel();
    crate::agent::APPROVAL_BEFORE_RECORD_HOLDS
        .lock()
        .insert(here_drop.clone(), (b_entered_tx, b_release_rx));
    let waiter_b = {
        let core = core.clone();
        let tid = here_drop.clone();
        tokio::spawn(async move {
            crate::agent::with_session_for_test(&tid, drop_epoch, async {
                core.state
                    .agent
                    .approval(&core, &tid, "b", "Gate B".into(), None)
                    .await
            })
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), b_entered_rx).await??;

    // Approve A so A exits while B is still registered unrecorded.
    core.state.agent.approve_in(&here_drop, &req_a, true)?;
    assert!(settled(waiter_a).await);
    assert_eq!(
        core.state.store.lock().thread(&here_drop)?.status,
        Status::Waiting
    );

    // Abort B at its `.await` before record_or_grant_approval -> ApprovalGuard::drop
    // runs with recorded == false and restores Running without ever inserting item "b".
    waiter_b.abort();
    let _ = waiter_b.await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while core.state.store.lock().thread(&here_drop)?.status != Status::Running {
        assert!(
            tokio::time::Instant::now() < deadline,
            "dropping the last unrecorded in-turn waiter must restore Running"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let req_b = format!("{here_drop}:b");
    assert!(
        core.state.store.lock().item(&here_drop, &req_b)?.is_none(),
        "aborted unrecorded waiter must never persist an approval item"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_before_approval_record_and_cross_epoch_lifetime_isolation() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;

    // (a) Stop arrives between registration and record_or_grant_approval on a thread
    //     that already holds a standing Shell grant: must return false and stay Idle.
    let here = idle_thread(&core, root.path())?;
    core.state
        .store
        .lock()
        .set_allowed(&here, ApprovalRule::Shell, true)?;
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    crate::agent::gate_hook::install(
        &here,
        "approval-before-record",
        Box::new(move || {
            let _ = entered_tx.send(());
            let _ = release_rx.recv();
        }),
    );
    let stale_waiter = {
        let core = core.clone();
        let tid = here.clone();
        tokio::spawn(async move {
            core.state
                .agent
                .approval(
                    &core,
                    &tid,
                    "stale-grant",
                    "bash\necho hi".into(),
                    Some(ApprovalRule::Shell),
                )
                .await
        })
    };
    tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(5))).await??;
    dispatch(&core, Actor::User, Action::Stop { id: here.clone() }).await?;
    let _ = release_tx.send(());
    assert!(
        !settled(stale_waiter).await,
        "Stop before record_or_grant must fence even a standing-grant fast-path"
    );
    assert_eq!(core.state.store.lock().thread(&here)?.status, Status::Idle);

    // (b) Old waiter survives Stop (paused before finish_approval) while a new-epoch
    //     waiter runs and finishes first: new-epoch waiter restores Idle without being
    //     blocked by the stale epoch's lifetime, and stale waiter cannot clobber it.
    let cross = idle_thread(&core, root.path())?;
    let old_waiter = {
        let core = core.clone();
        let tid = cross.clone();
        tokio::spawn(async move {
            core.state
                .agent
                .approval(&core, &tid, "shared", "Old epoch".into(), None)
                .await
        })
    };
    let req_shared = format!("{cross}:shared");
    asked(&core, &cross, &req_shared).await;

    let (old_finish_tx, old_finish_rx) = std::sync::mpsc::channel();
    let (old_release_tx, old_release_rx) = std::sync::mpsc::channel();
    crate::agent::gate_hook::install(
        &cross,
        "approval-before-finish",
        Box::new(move || {
            let _ = old_finish_tx.send(());
            let _ = old_release_rx.recv();
        }),
    );
    dispatch(&core, Actor::User, Action::Stop { id: cross.clone() }).await?;
    tokio::task::spawn_blocking(move || old_finish_rx.recv_timeout(Duration::from_secs(5)))
        .await??;
    assert_eq!(core.state.store.lock().thread(&cross)?.status, Status::Idle);

    // New-epoch waiter starts under the same item ID and is approved first.
    let new_waiter = {
        let core = core.clone();
        let tid = cross.clone();
        tokio::spawn(async move {
            core.state
                .agent
                .approval(&core, &tid, "shared", "New epoch".into(), None)
                .await
        })
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while core
        .state
        .store
        .lock()
        .item(&cross, &req_shared)?
        .and_then(|row| row["text"].as_str().map(str::to_owned))
        .as_deref()
        != Some("New epoch")
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "new-epoch waiter never persisted its approval item"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    core.state.agent.approve_in(&cross, &req_shared, true)?;
    assert!(settled(new_waiter).await);
    assert_eq!(
        core.state.store.lock().thread(&cross)?.status,
        Status::Idle,
        "new-epoch waiter must restore Idle even while old-epoch waiter has not finished"
    );

    // Release old-epoch waiter: must NOT overwrite status or new-epoch's Approved item.
    let _ = old_release_tx.send(());
    assert!(!settled(old_waiter).await);
    let store = core.state.store.lock();
    assert_eq!(store.thread(&cross)?.status, Status::Idle);
    let row = crate::store::rows(
        &store.conn,
        "SELECT body FROM items WHERE thread_id=?1 AND id=?2",
        [&cross, &req_shared],
    )?
    .pop()
    .expect("approval item");
    assert_eq!(row["state"], "resolved");
    assert_eq!(row["text"], "Approved");

    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_all_and_session_exit_between_sender_removal_and_cleanup() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;

    // (a) StopAll runs AFTER approve_in removes the oneshot sender and BEFORE
    //     finish_approval acquires store.lock(): interrupted_by_all must stay false.
    let here = idle_thread(&core, root.path())?;
    let waiter = {
        let core = core.clone();
        let tid = here.clone();
        tokio::spawn(async move {
            core.state
                .agent
                .approval(&core, &tid, "race-stopall", "Approve".into(), None)
                .await
        })
    };
    let req = format!("{here}:race-stopall");
    asked(&core, &here, &req).await;

    let (paused_tx, paused_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    crate::agent::gate_hook::install(
        &here,
        "approval-before-finish",
        Box::new(move || {
            let _ = paused_tx.send(());
            let _ = release_rx.recv();
        }),
    );
    core.state.agent.approve_in(&here, &req, true)?;
    tokio::task::spawn_blocking(move || paused_rx.recv_timeout(Duration::from_secs(5))).await??;
    assert!(!core.state.agent.awaits_approval(&here));
    assert_eq!(core.state.store.lock().thread(&here)?.status, Status::Idle);

    dispatch(
        &core,
        Actor::User,
        Action::StopAll {
            include_acting: false,
        },
    )
    .await?;
    assert!(
        !core.state.store.lock().thread(&here)?.interrupted_by_all,
        "StopAll between sender removal and DB cleanup must not set interrupted_by_all"
    );
    let _ = release_tx.send(());
    assert!(settled(waiter).await);
    assert_eq!(core.state.store.lock().thread(&here)?.status, Status::Idle);

    // (b) Idle session exits AFTER approve_in removes the sender and BEFORE
    //     finish_approval acquires store.lock(): finish_session must NOT write
    //     Disconnected, and status stays Idle cleanly.
    let sess = idle_thread(&core, root.path())?;
    let epoch = core.state.agent.kill_epoch(&sess);
    let waiter = {
        let core = core.clone();
        let tid = sess.clone();
        tokio::spawn(async move {
            core.state
                .agent
                .approval(&core, &tid, "race-session", "Approve".into(), None)
                .await
        })
    };
    let req_sess = format!("{sess}:race-session");
    asked(&core, &sess, &req_sess).await;

    let (paused_tx, paused_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    crate::agent::gate_hook::install(
        &sess,
        "approval-before-finish",
        Box::new(move || {
            let _ = paused_tx.send(());
            let _ = release_rx.recv();
        }),
    );
    core.state.agent.approve_in(&sess, &req_sess, true)?;
    tokio::task::spawn_blocking(move || paused_rx.recv_timeout(Duration::from_secs(5))).await??;

    crate::agent::finish_idle_session_for_test(&core, &sess, epoch).await;
    assert_eq!(
        core.state.store.lock().thread(&sess)?.status,
        Status::Idle,
        "finish_session must preserve Idle while outside-turn approval cleanup is pending"
    );

    let _ = release_tx.send(());
    assert!(settled(waiter).await);
    assert_eq!(core.state.store.lock().thread(&sess)?.status, Status::Idle);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_registration_cannot_cancel_newer_epoch_waiter() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let here = idle_thread(&core, root.path())?;

    // Pause waiter A right after capturing initial_epochs and BEFORE registration.
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    crate::agent::APPROVAL_BEFORE_REGISTER_HOLDS
        .lock()
        .insert(here.clone(), (entered_tx, release_rx));
    let waiter_a = {
        let core = core.clone();
        let tid = here.clone();
        tokio::spawn(async move {
            core.state
                .agent
                .approval(&core, &tid, "same", "Stale waiter".into(), None)
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), entered_rx).await??;

    // Stop advances stop_epoch, then waiter B registers under the SAME item ID.
    dispatch(&core, Actor::User, Action::Stop { id: here.clone() }).await?;
    let waiter_b = {
        let core = core.clone();
        let tid = here.clone();
        tokio::spawn(async move {
            core.state
                .agent
                .approval(&core, &tid, "same", "Fresh waiter".into(), None)
                .await
        })
    };
    let req = format!("{here}:same");
    asked(&core, &here, &req).await;

    // Releasing stale waiter A must fail closed without overwriting waiter B's sender.
    let _ = release_tx.send(());
    assert!(
        !settled(waiter_a).await,
        "stale waiter waking after Stop must fail closed before registering"
    );
    assert!(
        core.state.agent.awaits_approval(&here),
        "stale waiter must not overwrite or drop newer-epoch waiter's pending sender"
    );

    core.state.agent.approve_in(&here, &req, true)?;
    assert!(settled(waiter_b).await);
    assert_eq!(core.state.store.lock().thread(&here)?.status, Status::Idle);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unrecorded_same_id_replacement_never_orphans_persisted_approval() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let here = idle_thread(&core, root.path())?;

    // Waiter A persists a pending approval under ID "dup".
    let waiter_a = {
        let core = core.clone();
        let tid = here.clone();
        tokio::spawn(async move {
            core.state
                .agent
                .approval(
                    &core,
                    &tid,
                    "dup",
                    "bash\necho a".into(),
                    Some(ApprovalRule::Shell),
                )
                .await
        })
    };
    let req = format!("{here}:dup");
    asked(&core, &here, &req).await;

    // Hold waiter A before finish_approval writes its resolution to SQLite.
    let (a_paused_tx, a_paused_rx) = std::sync::mpsc::channel();
    let (a_release_tx, a_release_rx) = std::sync::mpsc::channel();
    crate::agent::gate_hook::install(
        &here,
        "approval-before-finish",
        Box::new(move || {
            let _ = a_paused_tx.send(());
            let _ = a_release_rx.recv();
        }),
    );
    // Grant Shell on the thread and approve A so A wakes and blocks at approval-before-finish.
    core.state
        .store
        .lock()
        .set_allowed(&here, ApprovalRule::Shell, true)?;
    core.state.agent.approve_in(&here, &req, true)?;
    tokio::task::spawn_blocking(move || a_paused_rx.recv_timeout(Duration::from_secs(5))).await??;

    // Waiter B registers under the SAME ID "dup" and immediately exits via Granted
    // WITHOUT writing a DB item (recorded == false).
    let waiter_b = {
        let core = core.clone();
        let tid = here.clone();
        tokio::spawn(async move {
            core.state
                .agent
                .approval(
                    &core,
                    &tid,
                    "dup",
                    "bash\necho b".into(),
                    Some(ApprovalRule::Shell),
                )
                .await
        })
    };
    assert!(settled(waiter_b).await);

    // Release waiter A: A is still the persisted owner of "dup" and must resolve it.
    let _ = a_release_tx.send(());
    assert!(settled(waiter_a).await);

    let store = core.state.store.lock();
    assert_eq!(store.thread(&here)?.status, Status::Idle);
    assert!(
        store.pending_approval(&here)?.is_none(),
        "unrecorded same-ID replacement must not orphan the persisted pending approval"
    );
    let row = store.item(&here, &req)?.expect("resolved approval item");
    assert_eq!(row["state"], "resolved");
    assert_eq!(row["text"], "Approved");

    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mixed_wrapped_and_direct_outside_turn_approvals_share_idle_lifecycle() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let here = idle_thread(&core, root.path())?;

    // Order 1: approve wrapped workflow approval first, then direct approval.
    let wrapped = {
        let core = core.clone();
        let tid = here.clone();
        tokio::spawn(crate::agent::with_external_workflow(async move {
            core.state
                .agent
                .approval(&core, &tid, "wrapped-1", "Wrapped op".into(), None)
                .await
        }))
    };
    let direct = {
        let core = core.clone();
        let tid = here.clone();
        tokio::spawn(async move {
            core.state
                .agent
                .approval(&core, &tid, "direct-1", "Direct op".into(), None)
                .await
        })
    };
    let req_w = format!("{here}:wrapped-1");
    let req_d = format!("{here}:direct-1");
    asked(&core, &here, &req_w).await;
    asked(&core, &here, &req_d).await;
    assert_eq!(core.state.store.lock().thread(&here)?.status, Status::Idle);

    core.state.agent.approve_in(&here, &req_w, true)?;
    assert!(settled(wrapped).await);
    {
        let store = core.state.store.lock();
        assert_eq!(store.thread(&here)?.status, Status::Idle);
        let d_item = store
            .item(&here, &req_d)?
            .expect("direct item still present");
        assert_eq!(
            d_item["state"], "pending",
            "settling wrapped outside-turn approval must NOT sweep concurrent direct approval"
        );
    }
    assert!(
        core.state.agent.awaits_approval(&here),
        "direct approval sender must remain live after wrapped approval finishes"
    );
    core.state.agent.approve_in(&here, &req_d, true)?;
    assert!(settled(direct).await);

    // Order 2: approve direct approval first, then wrapped workflow approval.
    let wrapped2 = {
        let core = core.clone();
        let tid = here.clone();
        tokio::spawn(crate::agent::with_external_workflow(async move {
            core.state
                .agent
                .approval(&core, &tid, "wrapped-2", "Wrapped op 2".into(), None)
                .await
        }))
    };
    let direct2 = {
        let core = core.clone();
        let tid = here.clone();
        tokio::spawn(async move {
            core.state
                .agent
                .approval(&core, &tid, "direct-2", "Direct op 2".into(), None)
                .await
        })
    };
    let req_w2 = format!("{here}:wrapped-2");
    let req_d2 = format!("{here}:direct-2");
    asked(&core, &here, &req_w2).await;
    asked(&core, &here, &req_d2).await;

    core.state.agent.approve_in(&here, &req_d2, false)?;
    assert!(!settled(direct2).await);
    {
        let store = core.state.store.lock();
        assert_eq!(store.thread(&here)?.status, Status::Idle);
        let w_item = store
            .item(&here, &req_w2)?
            .expect("wrapped item still present");
        assert_eq!(w_item["state"], "pending");
    }
    core.state.agent.approve_in(&here, &req_w2, true)?;
    assert!(settled(wrapped2).await);
    assert_eq!(core.state.store.lock().thread(&here)?.status, Status::Idle);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn outside_turn_callers_reject_non_idle_and_cancel_on_turn_lifecycle() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let gateway_failure = crate::model::FailedOn::Gateway {
        base_url: "https://example.invalid".into(),
        since: "2026-01-01T00:00:00Z".into(),
        attempts: 2,
    };

    // BOTH wrapped (`with_external_workflow`) AND unmarked direct `Agent::approval`
    // (no matching `SESSION`) must reject every non-Idle status and active turns.
    for (status, active_turn, failed_on) in [
        (Status::Running, false, None),
        (Status::Running, true, None),
        (Status::Waiting, false, None),
        (Status::Failed, false, Some(gateway_failure.clone())),
        (Status::Disconnected, false, None),
        (Status::Killed, false, None),
        (Status::Delegating, false, None),
    ] {
        let tid = idle_thread(&core, root.path())?;
        {
            let store = core.state.store.lock();
            let mut row = store.thread(&tid)?;
            row.status = status;
            row.active_turn = active_turn;
            row.failed_on = failed_on.clone();
            store.save_thread(&row)?;
        }
        let wrapped_allowed = crate::agent::with_external_workflow(core.state.agent.approval(
            &core,
            &tid,
            "reject-wrapped",
            "Should reject".into(),
            None,
        ))
        .await;
        assert!(
            !wrapped_allowed,
            "wrapped workflow approval must reject {status:?} (active_turn={active_turn})"
        );
        let direct_allowed = core
            .state
            .agent
            .approval(&core, &tid, "reject-direct", "Should reject".into(), None)
            .await;
        assert!(
            !direct_allowed,
            "unmarked direct approval without SESSION must reject {status:?} (active_turn={active_turn})"
        );
        let after = core.state.store.lock().thread(&tid)?;
        assert_eq!(after.status, status);
        assert_eq!(after.failed_on, failed_on);
        assert!(core.state.store.lock().pending_approval(&tid)?.is_none());
    }

    // A SESSION scoped to thread A must NOT grant in-turn ownership on a different Running thread B.
    let thread_a = thread(&core, root.path())?;
    let thread_b = thread(&core, root.path())?;
    let epoch_a = core.state.agent.kill_epoch(&thread_a);
    let cross_session_allowed = crate::agent::with_session_for_test(
        &thread_a,
        epoch_a,
        core.state.agent.approval(
            &core,
            &thread_b,
            "cross-session",
            "Wrong session thread".into(),
            None,
        ),
    )
    .await;
    assert!(
        !cross_session_allowed,
        "SESSION for thread A must not take in-turn ownership on Running thread B"
    );

    // On an Idle thread, an outside-turn approval stays Idle; when a real turn takes over
    // (`Status::Running, turn: true`), the outside-turn approval is immediately declined,
    // Running is preserved, an overlapping SESSION mid-turn approval transitions Running ->
    // Waiting -> Running cleanly, AND committing a non-busy status (`Status::Idle`) cancels
    // any live approval sender so no caller is left hanging behind a swept card.
    let tid = idle_thread(&core, root.path())?;
    let ext_waiter = {
        let core = core.clone();
        let tid = tid.clone();
        tokio::spawn(crate::agent::with_external_workflow(async move {
            core.state
                .agent
                .approval(&core, &tid, "ext-1", "External op".into(), None)
                .await
        }))
    };
    let ext_req = format!("{tid}:ext-1");
    asked(&core, &tid, &ext_req).await;
    assert_eq!(core.state.store.lock().thread(&tid)?.status, Status::Idle);

    let (ext_paused_tx, ext_paused_rx) = std::sync::mpsc::channel();
    let (ext_release_tx, ext_release_rx) = std::sync::mpsc::channel();
    crate::agent::gate_hook::install(
        &tid,
        "approval-before-finish",
        Box::new(move || {
            let _ = ext_paused_tx.send(());
            let _ = ext_release_rx.recv();
        }),
    );

    crate::agent::emit(
        &core,
        &tid,
        crate::model::RuntimeEvent::Status {
            status: Status::Running,
            turn: true,
            failed_on: None,
        },
    );
    tokio::task::spawn_blocking(move || ext_paused_rx.recv_timeout(Duration::from_secs(5)))
        .await??;
    {
        let store = core.state.store.lock();
        let after = store.thread(&tid)?;
        assert_eq!(after.status, Status::Running);
        assert!(after.active_turn);
        assert!(
            store.pending_approval(&tid)?.is_none(),
            "turn takeover must sweep pending outside-turn approval cards atomically before waiter resumes"
        );
        let row = store
            .item(&tid, &ext_req)?
            .expect("takeover-swept external item");
        assert_eq!(row["state"], "resolved");
        assert_eq!(row["text"], "Declined");
        assert!(store.needs_human(Some(&tid))?.is_empty());
    }

    // Immediate mid-turn approval (inside SESSION scope) overlapping the paused external waiter.
    let kill_epoch = core.state.agent.kill_epoch(&tid);
    let turn_waiter = {
        let core = core.clone();
        let tid = tid.clone();
        tokio::spawn(async move {
            crate::agent::with_session_for_test(&tid, kill_epoch, async {
                core.state
                    .agent
                    .approval(&core, &tid, "turn-1", "Mid-turn op".into(), None)
                    .await
            })
            .await
        })
    };
    let turn_req = format!("{tid}:turn-1");
    asked(&core, &tid, &turn_req).await;
    assert_eq!(
        core.state.store.lock().thread(&tid)?.status,
        Status::Waiting
    );
    core.state.agent.approve_in(&tid, &turn_req, true)?;
    assert!(settled(turn_waiter).await);
    assert_eq!(
        core.state.store.lock().thread(&tid)?.status,
        Status::Running,
        "mid-turn approval overlapping a cancelled external approval must restore Running"
    );

    // Release cancelled external waiter: resolves its own item Declined without touching Running.
    let _ = ext_release_tx.send(());
    assert!(
        !settled(ext_waiter).await,
        "turn takeover must decline live external workflow approvals"
    );
    {
        let store = core.state.store.lock();
        let after = store.thread(&tid)?;
        assert_eq!(after.status, Status::Running);
        assert!(after.active_turn);
        let row = store.item(&tid, &ext_req)?.expect("declined external item");
        assert_eq!(row["state"], "resolved");
        assert_eq!(row["text"], "Declined");
    }

    // Committing a non-busy status (`Status::Idle`) while a live approval sender exists
    // must decline that sender so no caller stays suspended behind a swept card.
    let swept_waiter = {
        let core = core.clone();
        let tid = tid.clone();
        tokio::spawn(async move {
            crate::agent::with_session_for_test(&tid, kill_epoch, async {
                core.state
                    .agent
                    .approval(&core, &tid, "swept-1", "Will be swept".into(), None)
                    .await
            })
            .await
        })
    };
    let swept_req = format!("{tid}:swept-1");
    asked(&core, &tid, &swept_req).await;
    crate::agent::emit(
        &core,
        &tid,
        crate::model::RuntimeEvent::Status {
            status: Status::Idle,
            turn: false,
            failed_on: None,
        },
    );
    assert!(
        !settled(swept_waiter).await,
        "non-busy status commit that sweeps DB cards must decline live approval senders"
    );
    assert_eq!(core.state.store.lock().thread(&tid)?.status, Status::Idle);
    assert!(core.state.store.lock().pending_approval(&tid)?.is_none());

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clean_shutdown_and_crash_recovery_for_outside_turn_approvals() -> Result<()> {
    // Part 1: Clean daemon shutdown (`shutdown()` + fallible `settle_external_approvals`)
    // resolves outside-turn approvals on Idle threads to Declined on disk BEFORE exit,
    // while leaving a real mid-turn Waiting thread untouched for restart recovery.
    let clean_root = tempfile::tempdir()?;
    let (t_clean, t_mid_turn) = {
        let core = core(clean_root.path())?;
        let t_clean = idle_thread(&core, clean_root.path())?;
        let t_mid_turn = thread(&core, clean_root.path())?;
        let mid_epoch = core.state.agent.kill_epoch(&t_mid_turn);

        let ext_waiter = {
            let core = core.clone();
            let tid = t_clean.clone();
            tokio::spawn(crate::agent::with_external_workflow(async move {
                core.state
                    .agent
                    .approval(&core, &tid, "clean", "External op".into(), None)
                    .await
            }))
        };
        let req = format!("{t_clean}:clean");
        asked(&core, &t_clean, &req).await;

        let mid_waiter = {
            let core = core.clone();
            let tid = t_mid_turn.clone();
            tokio::spawn(async move {
                crate::agent::with_session_for_test(&tid, mid_epoch, async {
                    core.state
                        .agent
                        .approval(&core, &tid, "mid", "Mid-turn op".into(), None)
                        .await
                })
                .await
            })
        };
        asked(&core, &t_mid_turn, &format!("{t_mid_turn}:mid")).await;

        core.state.agent.shutdown();
        core.state.agent.settle_external_approvals(&core)?;
        assert!(
            !settled(ext_waiter).await,
            "shutdown must decline live external workflow approvals"
        );
        mid_waiter.abort();
        let _ = mid_waiter.await;

        // Verify on-disk SQLite rows directly BEFORE Store::open runs.
        let store = core.state.store.lock();
        let row = store.thread(&t_clean)?;
        assert_eq!(row.status, Status::Idle);
        assert!(!row.queue_paused);
        assert!(store.pending_approval(&t_clean)?.is_none());
        let item = store.item(&t_clean, &req)?.expect("declined item");
        assert_eq!(item["state"], "resolved");
        assert_eq!(item["text"], "Declined");
        assert_eq!(
            store.thread(&t_mid_turn)?.status,
            Status::Waiting,
            "settle_external_approvals must leave mid-turn Waiting threads for restart recovery"
        );
        (t_clean, t_mid_turn)
    };
    let clean_reopened = Store::open(clean_root.path())?;
    assert_eq!(clean_reopened.thread(&t_clean)?.status, Status::Idle);
    assert!(!clean_reopened.thread(&t_clean)?.queue_paused);
    assert_eq!(
        clean_reopened.thread(&t_mid_turn)?.status,
        Status::Disconnected
    );
    assert!(clean_reopened.thread(&t_mid_turn)?.queue_paused);

    // Part 2: Shutdown racing with a claimed `approve_for_thread` whose grant
    // persistence fails must decline the claimed external sender instead of
    // unclaiming it and stranding the caller behind a settled DB card.
    let claim_root = tempfile::tempdir()?;
    {
        let core = core(claim_root.path())?;
        let tid = idle_thread(&core, claim_root.path())?;
        let waiter = {
            let core = core.clone();
            let tid = tid.clone();
            tokio::spawn(crate::agent::with_external_workflow(async move {
                core.state
                    .agent
                    .approval(
                        &core,
                        &tid,
                        "claimed",
                        "bash\necho claimed".into(),
                        Some(ApprovalRule::Shell),
                    )
                    .await
            }))
        };
        let req = format!("{tid}:claimed");
        asked(&core, &tid, &req).await;

        let shutdown_core = core.clone();
        let claim_err = core.state.agent.approve_for_thread(
            &core,
            &tid,
            &req,
            move |_store, _rule| -> Result<()> {
                // Shutdown runs while this claim holds `store.lock()`, then
                // grant persistence fails.
                shutdown_core.state.agent.shutdown();
                anyhow::bail!("injected grant persistence failure during shutdown")
            },
        );
        assert!(claim_err.is_err());
        assert!(
            !settled(waiter).await,
            "approve_for_thread itself must decline claimed external approval on shutdown before settle_external_approvals runs"
        );
        core.state.agent.settle_external_approvals(&core)?;
        let store = core.state.store.lock();
        assert!(store.pending_approval(&tid)?.is_none());
        let item = store.item(&tid, &req)?.expect("declined claimed item");
        assert_eq!(item["state"], "resolved");
        assert_eq!(item["text"], "Declined");
    }

    // Part 3: `settle_external_approvals` surfaces DB errors instead of swallowing them.
    let err_root = tempfile::tempdir()?;
    {
        let core = core(err_root.path())?;
        let tid = idle_thread(&core, err_root.path())?;
        let waiter = {
            let core = core.clone();
            let tid = tid.clone();
            tokio::spawn(crate::agent::with_external_workflow(async move {
                core.state
                    .agent
                    .approval(&core, &tid, "err", "External op".into(), None)
                    .await
            }))
        };
        asked(&core, &tid, &format!("{tid}:err")).await;
        core.state.store.lock().conn.execute_batch(
            "CREATE TRIGGER fail_shutdown_settle
             BEFORE UPDATE ON items
             BEGIN
                 SELECT RAISE(ABORT, 'injected shutdown settlement failure');
             END;",
        )?;
        core.state.agent.shutdown();
        let settle_err = core
            .state
            .agent
            .settle_external_approvals(&core)
            .expect_err("settle_external_approvals must surface SQLite errors");
        assert!(
            settle_err
                .to_string()
                .contains("injected shutdown settlement failure")
                || format!("{settle_err:#}").contains("injected shutdown settlement failure"),
            "{settle_err:#}"
        );
        assert!(!settled(waiter).await);
    }

    // Part 4: Unclean SIGKILL crash recovery (no `settle_external_approvals`):
    // clean shutdown above leaves 0 pending cards on disk; under SIGKILL + downgrade
    // to `HEAD`, keeping `Status::Idle` on disk prevents `HEAD`'s `mid_turn`
    // recovery from pausing the thread's queue or marking it `Disconnected` (while
    // the orphan approval card itself is swept on startup by this `Store::open` or
    // on the next non-busy status event on `HEAD`). Legacy `Waiting` snapshots
    // still recover as interrupted `Disconnected`.
    let crash_root = tempfile::tempdir()?;
    let (t_idle, t_legacy) = {
        let core = core(crash_root.path())?;
        let t_idle = idle_thread(&core, crash_root.path())?;
        let t_legacy = idle_thread(&core, crash_root.path())?;

        let waiter = {
            let c = core.clone();
            let id = t_idle.clone();
            tokio::spawn(crate::agent::with_external_workflow(async move {
                c.state
                    .agent
                    .approval(&c, &id, "r", "Approve".into(), None)
                    .await
            }))
        };
        asked(&core, &t_idle, &format!("{t_idle}:r")).await;

        // Verify on-disk status is ALREADY Idle even before crash recovery runs.
        assert_eq!(
            core.state.store.lock().thread(&t_idle)?.status,
            Status::Idle
        );

        {
            let store = core.state.store.lock();
            let mut row = store.thread(&t_legacy)?;
            row.status = Status::Waiting;
            row.active_turn = false;
            let mut body = serde_json::to_value(&row)?;
            body.as_object_mut().unwrap().remove("activeTurn");
            store.conn.execute(
                "UPDATE threads SET body=?2 WHERE id=?1",
                rusqlite::params![t_legacy, body.to_string()],
            )?;
            let item = json!({
                "id": format!("{t_legacy}:legacy"),
                "threadId": t_legacy,
                "kind": "approval",
                "text": "Legacy tool",
                "state": "pending",
            })
            .to_string();
            store.conn.execute(
                "INSERT INTO items(thread_id, id, body, seq) VALUES (?1, ?2, ?3, 10)",
                rusqlite::params![t_legacy, format!("{t_legacy}:legacy"), item],
            )?;
        }

        // Skip settle_external_approvals to simulate a hard SIGKILL crash.
        core.state.agent.shutdown();
        waiter.abort();
        let _ = waiter.await;
        (t_idle, t_legacy)
    };

    let reopened = Store::open(crash_root.path())?;
    for (tid, expected_status, expected_paused) in [
        (&t_idle, Status::Idle, false),
        (&t_legacy, Status::Disconnected, true),
    ] {
        let row = reopened.thread(tid)?;
        assert_eq!(row.status, expected_status, "thread {tid}");
        assert_eq!(row.queue_paused, expected_paused, "thread {tid}");
        assert!(
            reopened.pending_approval(tid)?.is_none(),
            "pending approval must be resolved on {tid}"
        );
    }
    assert!(
        !reopened
            .restart
            .as_ref()
            .expect("restart")
            .interrupted
            .iter()
            .any(|each| each.id == t_idle),
        "outside-turn approval waits must not be reported as newly interrupted turns"
    );
    assert!(
        reopened
            .restart
            .as_ref()
            .expect("restart")
            .interrupted
            .iter()
            .any(|each| each.id == t_legacy),
        "legacy mid-turn snapshot without activeTurn must recover as interrupted"
    );
    Ok(())
}
