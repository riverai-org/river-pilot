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
    tokio::spawn(async move {
        core.state
            .agent
            .tool_approval(&core, &thread, request)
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
        tokio::spawn(async move {
            core.state
                .agent
                .approval(&core, &here, "ask-1", "an ask".to_owned(), None)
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
    let answered = tokio::time::timeout(
        Duration::from_secs(10),
        core.state.agent.approval(
            &core,
            &here,
            "late",
            "bash\ntrue".to_owned(),
            Some(ApprovalRule::Shell),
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
    let mut ask = Box::pin(core.state.agent.approval(
        core,
        thread,
        name,
        "bash\ntrue".to_owned(),
        Some(ApprovalRule::Shell),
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
                        let mut ask = Box::pin(core.state.agent.approval(
                            &core,
                            &here,
                            "one",
                            "edit_file\n{}".to_owned(),
                            Some(ApprovalRule::Edits),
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
