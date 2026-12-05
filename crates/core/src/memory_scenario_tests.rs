//! The first usable slice of memory, as the user drives it: Remember this
//! on a message, the Memory view's operations, the `recall` tool, and the
//! scenarios the plan names.

use std::{path::Path, sync::Arc};

use anyhow::Result;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::{Action, Actor, dispatch},
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    memory::{Kind, MemoryOp, Participation, RecallArgs, Status},
    model::Workspace,
    stop_all_tests::{locked_store, reopen_with},
    store::Store,
};

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

/// Every event the core emitted, by name.
struct Recorded(parking_lot::Mutex<Vec<String>>);

impl Events for Recorded {
    fn emit(&self, name: &str, _: Value) -> Result<()> {
        self.0.lock().push(name.to_owned());
        Ok(())
    }
}

fn core(root: &Path) -> Result<Core> {
    core_with(root, Arc::new(Silent))
}

fn core_with(root: &Path, events: Arc<dyn Events>) -> Result<Core> {
    let mut config = Config::default();
    config.memory.enabled = true;
    let state = State::new(
        Install {
            root: root.to_path_buf(),
            resource_dir: root.to_path_buf(),
            system_config_dir: root.to_path_buf(),
            version: "test".into(),
        },
        locked_store(root)?,
        config,
        None,
    )?;
    Ok(Core::new(Arc::new(state), events, Arc::new(NoopPlatform)))
}

fn thread(store: &mut Store, cwd: &str, repository: Option<&str>) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Thread",
        Workspace {
            cwd: cwd.to_owned(),
            repository: repository.map(str::to_owned),
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(id)
}

fn user_message(store: &mut Store, thread: &str, id: &str, text: &str) -> Result<()> {
    store.event(&json!({"kind":"item","threadId":thread,"item":{
        "id":id,"threadId":thread,"kind":"user","text":text,"state":"complete",
        "message":{"type":"text","text":text}}}))?;
    Ok(())
}

fn assistant_message(store: &mut Store, thread: &str, id: &str, text: &str) -> Result<()> {
    store.event(&json!({"kind":"item","threadId":thread,"item":{
        "id":id,"threadId":thread,"kind":"assistant","text":text,"state":"complete"}}))?;
    Ok(())
}

async fn memory(core: &Core, op: MemoryOp) -> Result<Value> {
    dispatch(core, Actor::User, Action::Memory { op }).await
}

/// Plans the dream for `slot` and, when it has conversations to analyze,
/// runs their analyses with `reply` standing in for the model, then asks
/// the memory agent for the dream — what the scheduler's tick does in the
/// background. Whether there was anything to analyze.
async fn dream_finding(
    core: &Core,
    slot: &str,
    reply: impl Fn(&crate::memory_dream::Call) -> Result<String>,
) -> Result<bool> {
    let Some((agent, plan)) = crate::memory_agent::due(core, slot)? else {
        return Ok(false);
    };
    crate::memory_agent::analyze_and_ask(core, &agent, plan, |call| {
        let reply = reply(&call);
        async move {
            Ok(crate::memory_dream::Reply {
                text: reply?,
                truncated: false,
                tokens_in: 100,
                tokens_out: 10,
            })
        }
    })
    .await?;
    Ok(true)
}

/// `dream_finding` with analyses that find nothing.
async fn dream(core: &Core, slot: &str) -> Result<bool> {
    dream_finding(core, slot, |_| {
        Ok(json!({"summary": "Nothing of note."}).to_string())
    })
    .await
}

#[tokio::test]
async fn a_directive_remembered_in_one_thread_is_what_another_sees_next() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (a, b) = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        let b = thread(&mut store, "/work/two", Some("/work/two/.git"))?;
        user_message(
            &mut store,
            &a,
            "m1",
            "remember: use the LLM gateway, not OpenRouter, for evals and RL judging",
        )?;
        (a, b)
    };
    let note = memory(
        &core,
        MemoryOp::Approve {
            request: None,
            source_thread: Some(a.clone()),
            source_item: Some("m1".into()),
            text: "Use the LLM gateway, not OpenRouter, for evals and RL judging.".into(),
            scope: None,
            kind: Kind::Rule,
            replaces: None,
        },
    )
    .await?;
    assert_eq!(note["class"], "directive");
    assert_eq!(note["status"], "verified");
    assert_eq!(note["author"]["who"], "human");
    assert_eq!(note["author"]["thread"], a);
    assert_eq!(note["author"]["item"], "m1");
    let preview = memory(&core, MemoryOp::Preview { thread: b.clone() }).await?;
    assert!(preview["participation"]["consume"].as_bool().unwrap());
    assert_eq!(preview["context"]["repo"], "/work/two/.git");
    assert!(
        preview["layer"]
            .as_str()
            .unwrap()
            .contains("not OpenRouter")
    );
    assert_eq!(preview["injected"][0], note["id"]);
    let listed = memory(&core, MemoryOp::List).await?;
    assert_eq!(listed["notes"].as_array().unwrap().len(), 1);
    assert!(listed["setting"]["enabled"].as_bool().unwrap());

    // The recall tool, as thread B's agent calls it.
    let found = crate::memory::recall_for(&core, &b, RecallArgs::default())?;
    assert_eq!(found["notes"][0]["id"], note["id"]);
    let none = crate::memory::recall_for(
        &core,
        &b,
        RecallArgs {
            query: Some("fridays".into()),
            ..RecallArgs::default()
        },
    )?;
    assert!(none["notes"].as_array().unwrap().is_empty());
    Ok(())
}

#[tokio::test]
async fn provenance_comes_from_the_stored_message_and_an_agents_text_stays_the_agents() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let a = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", None)?;
        assistant_message(
            &mut store,
            &a,
            "r1",
            "I suggest we always deploy on Tuesdays.",
        )?;
        store.event(&json!({"kind":"item","threadId":a,"item":{
            "id":"t1","threadId":a,"kind":"tool","text":"ran a command","state":"complete"}}))?;
        a
    };
    let proposal = memory(
        &core,
        MemoryOp::Approve {
            request: None,
            source_thread: Some(a.clone()),
            source_item: Some("r1".into()),
            text: "Deploy on Tuesdays.".into(),
            scope: Some("warp:w1".into()),
            kind: Kind::Rule,
            replaces: None,
        },
    )
    .await?;
    assert_eq!(proposal["class"], "directive", "the user approved it");
    assert_eq!(proposal["author"]["who"], "agent", "but did not write it");
    assert_eq!(proposal["scope"], "warp:w1");
    let refused = memory(
        &core,
        MemoryOp::Approve {
            request: None,
            source_thread: Some(a.clone()),
            source_item: Some("t1".into()),
            text: "ran a command".into(),
            scope: None,
            kind: Kind::Fact,
            replaces: None,
        },
    )
    .await
    .unwrap_err();
    assert!(format!("{refused:#}").contains("remembered"), "{refused:#}");
    let missing = memory(
        &core,
        MemoryOp::Approve {
            request: None,
            source_thread: Some(a),
            source_item: Some("nope".into()),
            text: "anything".into(),
            scope: None,
            kind: Kind::Fact,
            replaces: None,
        },
    )
    .await;
    assert!(missing.is_err());
    Ok(())
}

#[tokio::test]
async fn nothing_an_agent_can_call_records_or_changes_a_directive() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let a = thread(&mut core.state.store.lock(), "/work/one", None)?;
    let note = memory(
        &core,
        MemoryOp::Approve {
            request: None,
            source_thread: None,
            source_item: None,
            text: "The rule.".into(),
            scope: None,
            kind: Kind::Rule,
            replaces: None,
        },
    )
    .await?;
    // The agent actor is refused every memory action outright.
    for op in [
        MemoryOp::Approve {
            request: None,
            source_thread: None,
            source_item: None,
            text: "A forged rule.".into(),
            scope: None,
            kind: Kind::Rule,
            replaces: None,
        },
        MemoryOp::Invalidate {
            id: note["id"].as_str().unwrap().into(),
            revision: 1,
            reason: String::new(),
        },
        MemoryOp::Purge {
            id: note["id"].as_str().unwrap().into(),
            also: Vec::new(),
        },
    ] {
        let refused = dispatch(&core, Actor::Agent(a.clone()), Action::Memory { op })
            .await
            .unwrap_err();
        assert!(
            format!("{refused:#}").contains("Agents may only"),
            "{refused:#}"
        );
    }
    // And the window's action is no operation an agent can call: it is
    // no workflow operation at all, so `execute` refuses it as unknown
    // before anything runs. The agent's own tools are `recall`,
    // `remember`, and `forget`, none of which records or changes a
    // directive.
    {
        let store = core.state.store.lock();
        let mut running = store.thread(&a)?;
        running.active_turn = true;
        store.save_thread(&running)?;
    }
    let refused = crate::workflow::execute(
        &core,
        &a,
        "memory",
        json!({"op": "purge", "id": note["id"]}),
        true,
    )
    .await
    .unwrap_err();
    assert_eq!(
        format!("{refused:#}"),
        "Unknown River Pilot operation: memory"
    );
    let specs = crate::tools::specs(
        false,
        false,
        Participation {
            consume: true,
            capture: true,
        },
        false,
        false,
    );
    assert!(specs.iter().any(|spec| spec.name == crate::tools::RECALL));
    assert!(!specs.iter().any(|spec| spec.name == "memory"));
    assert_eq!(core.state.memory.snapshot().notes.len(), 1);
    Ok(())
}

#[tokio::test]
async fn turning_memory_off_withholds_the_layer_and_the_tool_and_on_again_finds_the_store_intact()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let a = thread(&mut core.state.store.lock(), "/work/one", None)?;
    let note = memory(
        &core,
        MemoryOp::Approve {
            request: None,
            source_thread: None,
            source_item: None,
            text: "The rule.".into(),
            scope: None,
            kind: Kind::Rule,
            replaces: None,
        },
    )
    .await?;
    core.state.config.lock().memory.enabled = false;
    let preview = memory(&core, MemoryOp::Preview { thread: a.clone() }).await?;
    assert!(!preview["participation"]["consume"].as_bool().unwrap());
    assert_eq!(preview["layer"], "");
    assert!(crate::memory::recall_for(&core, &a, RecallArgs::default()).is_err());
    let refused = memory(
        &core,
        MemoryOp::Approve {
            request: None,
            source_thread: None,
            source_item: None,
            text: "Another.".into(),
            scope: None,
            kind: Kind::Rule,
            replaces: None,
        },
    )
    .await
    .unwrap_err();
    assert!(format!("{refused:#}").contains("Settings"), "{refused:#}");
    let listed = memory(&core, MemoryOp::List).await?;
    assert_eq!(
        listed["notes"].as_array().unwrap().len(),
        1,
        "the store is untouched"
    );
    core.state.config.lock().memory.enabled = true;
    let preview = memory(&core, MemoryOp::Preview { thread: a.clone() }).await?;
    assert_eq!(preview["injected"][0], note["id"]);
    Ok(())
}

#[tokio::test]
async fn a_threads_choice_and_a_workspace_switch_change_what_it_sees() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let a = thread(
        &mut core.state.store.lock(),
        "/work/one",
        Some("/work/one/.git"),
    )?;
    let scoped = memory(
        &core,
        MemoryOp::Approve {
            request: None,
            source_thread: None,
            source_item: None,
            text: "Only in repo one.".into(),
            scope: Some("repo:/work/one/.git".into()),
            kind: Kind::Rule,
            replaces: None,
        },
    )
    .await?;
    let preview = memory(&core, MemoryOp::Preview { thread: a.clone() }).await?;
    assert_eq!(preview["injected"][0], scoped["id"]);
    memory(
        &core,
        MemoryOp::Choose {
            thread: a.clone(),
            participation: Some(crate::memory::Participation {
                consume: false,
                capture: true,
            }),
        },
    )
    .await?;
    let preview = memory(&core, MemoryOp::Preview { thread: a.clone() }).await?;
    assert_eq!(preview["layer"], "");
    assert_eq!(preview["chosen"]["consume"], false);
    memory(
        &core,
        MemoryOp::Choose {
            thread: a.clone(),
            participation: None,
        },
    )
    .await?;
    // The thread moves to another repository.
    {
        let mut store = core.state.store.lock();
        store.bind(
            &a,
            Workspace {
                cwd: "/work/two".into(),
                repository: Some("/work/two/.git".into()),
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
    }
    let preview = memory(&core, MemoryOp::Preview { thread: a.clone() }).await?;
    assert_eq!(preview["context"]["repo"], "/work/two/.git");
    assert!(preview["injected"].as_array().unwrap().is_empty());
    Ok(())
}

#[tokio::test]
async fn the_view_edits_invalidates_and_purges_with_revisions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let note = memory(
        &core,
        MemoryOp::Approve {
            request: None,
            source_thread: None,
            source_item: None,
            text: "The rule.".into(),
            scope: None,
            kind: Kind::Rule,
            replaces: None,
        },
    )
    .await?;
    let id = note["id"].as_str().unwrap().to_owned();
    let edited = memory(
        &core,
        MemoryOp::Edit {
            id: id.clone(),
            revision: 1,
            text: Some("The rule, clarified.".into()),
            scope: None,
            kind: None,
            importance: None,
            path: None,
            title: None,
        },
    )
    .await?;
    assert_eq!(edited["revision"], 2);
    assert!(
        memory(
            &core,
            MemoryOp::Edit {
                id: id.clone(),
                revision: 1,
                text: Some("stale".into()),
                scope: None,
                kind: None,
                importance: None,
                path: None,
                title: None,
            },
        )
        .await
        .is_err()
    );
    let retired = memory(
        &core,
        MemoryOp::Invalidate {
            id: id.clone(),
            revision: 2,
            reason: "no longer true".into(),
        },
    )
    .await?;
    assert_eq!(retired["status"], json!(Status::Retired));
    memory(
        &core,
        MemoryOp::Purge {
            id: id.clone(),
            also: Vec::new(),
        },
    )
    .await?;
    let listed = memory(&core, MemoryOp::List).await?;
    assert!(listed["notes"].as_array().unwrap().is_empty());
    Ok(())
}

#[tokio::test]
async fn what_recall_hands_the_model_counts_as_exposure_and_the_log_keeps_no_text() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let a = thread(&mut core.state.store.lock(), "/work/one", None)?;
    let secret = "the customer's phone number is 555-0100";
    memory(
        &core,
        MemoryOp::Approve {
            request: None,
            source_thread: None,
            source_item: None,
            text: secret.into(),
            scope: None,
            kind: Kind::Fact,
            replaces: None,
        },
    )
    .await?;
    // The layer was never handed out, but recall was.
    assert!(!core.state.store.lock().consumed_memory(&a)?);
    let found = crate::memory::recall_for(&core, &a, RecallArgs::default())?;
    assert_eq!(found["notes"].as_array().unwrap().len(), 1);
    assert!(core.state.store.lock().consumed_memory(&a)?);
    // The generic action log carries the operation, never its text.
    let logged: Vec<String> = {
        let store = core.state.store.lock();
        let mut query = store
            .conn
            .prepare("SELECT body FROM events WHERE json_extract(body,'$.kind')='action'")?;
        query
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    assert!(!logged.is_empty());
    assert!(
        logged.iter().all(|body| !body.contains("555-0100")),
        "{logged:?}"
    );
    assert!(
        logged
            .iter()
            .any(|body| body.contains("\"op\":\"approve\""))
    );
    // Memory stays on this host: no operation routes elsewhere, and one
    // about a thread another host owns is refused (below).
    assert_eq!(
        (Action::Memory {
            op: MemoryOp::Preview { thread: a.clone() }
        })
        .thread_id(),
        None
    );
    assert_eq!((Action::Memory { op: MemoryOp::List }).thread_id(), None);
    Ok(())
}

#[tokio::test]
async fn memory_about_a_thread_another_host_owns_is_refused_and_a_peer_needs_the_capability()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let remote = {
        let mut store = core.state.store.lock();
        let id = thread(&mut store, "/work/one", None)?;
        let mut thread = store.thread(&id)?;
        thread.host = "another-daemon".into();
        store.save_thread(&thread)?;
        id
    };
    for op in [
        MemoryOp::Preview {
            thread: remote.clone(),
        },
        MemoryOp::Choose {
            thread: remote.clone(),
            participation: None,
        },
        MemoryOp::Approve {
            request: None,
            source_thread: Some(remote.clone()),
            source_item: Some("m1".into()),
            text: "words".into(),
            scope: None,
            kind: Kind::Rule,
            replaces: None,
        },
    ] {
        let refused = memory(&core, op).await.unwrap_err();
        assert!(
            format!("{refused:#}").contains("another host"),
            "{refused:#}"
        );
    }
    assert!(memory(&core, MemoryOp::List).await.is_ok());
    // A request to a daemon without memory would be dropped unanswered:
    // the link refuses it instead.
    assert_eq!(
        crate::session::Request::Act {
            action: Action::Memory { op: MemoryOp::List }
        }
        .requires(),
        Some(crate::link::MEMORY)
    );
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::MEMORY));
    // Confirming needs its own capability: a daemon from before would drop
    // the operation unanswered rather than refuse it.
    assert_eq!(
        crate::session::Request::Act {
            action: Action::Memory {
                op: MemoryOp::Promote {
                    id: "n".into(),
                    revision: 1,
                    request: None
                }
            }
        }
        .requires(),
        Some(crate::link::MEMORY_CONFIRM)
    );
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::MEMORY_CONFIRM));
    Ok(())
}

#[tokio::test]
async fn only_the_user_at_the_keyboard_touches_memory() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let a = thread(&mut core.state.store.lock(), "/work/one", None)?;
    let approve = || MemoryOp::Approve {
        request: None,
        source_thread: None,
        source_item: None,
        text: "The rule.".into(),
        scope: None,
        kind: Kind::Rule,
        replaces: None,
    };
    memory(&core, approve()).await?;
    let note = &memory(&core, MemoryOp::List).await?["notes"][0];
    let id = note["id"].as_str().unwrap().to_owned();
    let revision = note["revision"].as_u64().unwrap();
    let ops = || {
        vec![
            MemoryOp::List,
            MemoryOp::Preview { thread: a.clone() },
            approve(),
            MemoryOp::Edit {
                id: id.clone(),
                revision,
                text: Some("Another rule.".into()),
                scope: None,
                kind: None,
                importance: None,
                path: None,
                title: None,
            },
            MemoryOp::Invalidate {
                id: id.clone(),
                revision,
                reason: String::new(),
            },
            MemoryOp::Purge {
                id: id.clone(),
                also: Vec::new(),
            },
            MemoryOp::Choose {
                thread: a.clone(),
                participation: None,
            },
        ]
    };
    for actor in [
        Actor::Peer("linked-host".into()),
        Actor::Agent(a.clone()),
        Actor::RemoteControl,
        Actor::OnBehalf {
            agent: a.clone(),
            authority: crate::delegation::Authority::ActsForUser,
        },
        Actor::OnBehalf {
            agent: a.clone(),
            authority: crate::delegation::Authority::Captain,
        },
    ] {
        for op in ops() {
            let name = op.name();
            let refused = dispatch(&core, actor.clone(), Action::Memory { op }).await;
            assert!(refused.is_err(), "{actor:?} may not {name}");
        }
    }
    // Nor does the workflow path hand a peer what recall would: recall
    // runs only in the thread's own turn.
    for actor in [Actor::Peer("linked-host".into()), Actor::User] {
        let refused = crate::session::handle(
            &core,
            actor.clone(),
            crate::session::Request::Workflow {
                thread_id: a.clone(),
                operation: crate::tools::RECALL.to_owned(),
                input: Some(json!({})),
            },
        )
        .await;
        assert!(
            refused.is_err(),
            "{actor:?} may not recall through the workflow path"
        );
    }
    // Nothing changed: the one directive stands at its revision.
    let after = &memory(&core, MemoryOp::List).await?["notes"];
    assert_eq!(after.as_array().unwrap().len(), 1);
    assert_eq!(after[0]["revision"], revision);
    assert_eq!(after[0]["status"], "verified");
    Ok(())
}

#[tokio::test]
async fn a_message_recorded_before_messages_were_typed_is_read_from_its_fields() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let a = thread(&mut core.state.store.lock(), "/work/one", None)?;
    {
        let mut store = core.state.store.lock();
        for (id, extra) in [
            ("plain", json!({})),
            ("tick", json!({"scheduled": true})),
            ("resume", json!({"interruptedAt": "2026-11-08T00:00:00Z"})),
            ("answer", json!({"answerTo": "q1"})),
        ] {
            let mut item = json!({"id": id, "threadId": a, "kind": "user", "text": "The words.", "state": "complete"});
            for (key, value) in extra.as_object().unwrap() {
                item[key] = value.clone();
            }
            store.event(&json!({"kind": "item", "threadId": a, "item": item}))?;
        }
    }
    let approve = |item: &str| MemoryOp::Approve {
        request: None,
        source_thread: Some(a.clone()),
        source_item: Some(item.into()),
        text: "The words.".into(),
        scope: None,
        kind: Kind::Rule,
        replaces: None,
    };
    let note = memory(&core, approve("plain")).await?;
    assert_eq!(note["author"]["who"], "human");
    for item in ["tick", "resume", "answer"] {
        let refused = memory(&core, approve(item)).await.unwrap_err();
        assert!(
            format!("{refused:#}").contains("remembered"),
            "{item}: {refused:#}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn an_approval_retried_after_a_lost_answer_is_not_recorded_twice() -> Result<()> {
    struct FailOnce(parking_lot::Mutex<bool>);
    impl Events for FailOnce {
        fn emit(&self, name: &str, _: Value) -> Result<()> {
            if name == "river-pilot-memory" && std::mem::take(&mut *self.0.lock()) {
                anyhow::bail!("the window went away");
            }
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let core = core_with(
        root.path(),
        Arc::new(FailOnce(parking_lot::Mutex::new(true))),
    )?;
    let request = Uuid::new_v4().to_string();
    let approve = |request: Option<String>| MemoryOp::Approve {
        request,
        source_thread: None,
        source_item: None,
        text: "The rule.".into(),
        scope: None,
        kind: Kind::Rule,
        replaces: None,
    };
    // The first attempt commits, then its answer is lost.
    assert!(memory(&core, approve(Some(request.clone()))).await.is_err());
    assert_eq!(
        memory(&core, MemoryOp::List).await?["notes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // The same draft again returns what was recorded.
    let again = memory(&core, approve(Some(request.clone()))).await?;
    assert_eq!(
        memory(&core, MemoryOp::List).await?["notes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(again["text"], "The rule.");
    // A fresh request is a second memory; a malformed one is refused.
    memory(&core, approve(Some(Uuid::new_v4().to_string()))).await?;
    assert_eq!(
        memory(&core, MemoryOp::List).await?["notes"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(
        memory(&core, approve(Some("not-a-uuid".into())))
            .await
            .is_err()
    );
    Ok(())
}

#[test]
fn a_change_in_what_a_thread_consumes_starts_a_new_session_at_its_next_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = thread(&mut store, "/work/one", None)?;
    let thread = store.thread(&id)?;
    let config = Config::default();
    let off = crate::agent::TurnShape::of(&thread, &config).with_memory(Participation::NONE);
    let on = crate::agent::TurnShape::of(&thread, &config).with_memory(Participation {
        consume: true,
        capture: true,
    });
    assert_ne!(
        off, on,
        "recall and its guidance arrive with the next session"
    );
    Ok(())
}

#[tokio::test]
async fn letting_the_memory_agent_act_starts_its_next_session_anew_and_no_other_threads()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    let (agent, other) = {
        let mut store = core.state.store.lock();
        let other = thread(&mut store, "/work/one", None)?;
        (store.thread(&agent)?, store.thread(&other)?)
    };
    let shapes = |core: &Core| {
        let config = core.state.config.lock();
        (
            crate::agent::TurnShape::of(&agent, &config),
            crate::agent::TurnShape::of(&other, &config),
        )
    };
    let before = shapes(&core);
    core.state.config.lock().memory_agent.autonomous = true;
    let after = shapes(&core);
    // The agent's cached session, with its tool list, is replaced at its
    // next turn — in both directions — and nobody else's is.
    assert_ne!(
        before.0, after.0,
        "revise_memory arrives with the next session"
    );
    assert_eq!(before.1, after.1);
    core.state.config.lock().memory_agent.autonomous = false;
    assert_eq!(before.0, shapes(&core).0);
    // Memory off: the setting grants nothing, so the shape does not move.
    core.state.config.lock().memory.enabled = false;
    let off = shapes(&core).0;
    core.state.config.lock().memory_agent.autonomous = true;
    assert_eq!(off, shapes(&core).0);
    Ok(())
}

#[tokio::test]
async fn a_threads_first_exposure_tells_an_open_dialog() -> Result<()> {
    let root = tempfile::tempdir()?;
    let events = Arc::new(Recorded(parking_lot::Mutex::new(Vec::new())));
    let core = core_with(root.path(), events.clone())?;
    let a = thread(&mut core.state.store.lock(), "/work/one", None)?;
    memory(
        &core,
        MemoryOp::Approve {
            request: None,
            source_thread: None,
            source_item: None,
            text: "The rule.".into(),
            scope: None,
            kind: Kind::Rule,
            replaces: None,
        },
    )
    .await?;
    let before = events
        .0
        .lock()
        .iter()
        .filter(|name| *name == "river-pilot-memory")
        .count();
    crate::memory::recall_for(&core, &a, RecallArgs::default())?;
    let first = events
        .0
        .lock()
        .iter()
        .filter(|name| *name == "river-pilot-memory")
        .count();
    assert_eq!(first, before + 1, "the first exposure is announced");
    crate::memory::recall_for(&core, &a, RecallArgs::default())?;
    let again = events
        .0
        .lock()
        .iter()
        .filter(|name| *name == "river-pilot-memory")
        .count();
    assert_eq!(again, first, "later ones are not");
    Ok(())
}

/// Marks `thread` as in its turn and runs the agent's `operation` as the
/// harness would, with `input` as the user message the turn answers.
async fn in_turn(
    core: &Core,
    thread: &str,
    operation: &str,
    input: Option<&str>,
    args: Value,
) -> Result<Value> {
    {
        let store = core.state.store.lock();
        let mut running = store.thread(thread)?;
        running.active_turn = true;
        store.save_thread(&running)?;
    }
    crate::workflow::execute_in_turn(core, thread, operation, args, input).await
}

#[tokio::test]
async fn what_the_agent_remembers_is_a_proposal_the_user_confirms_into_a_directive() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (a, b) = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        let b = thread(&mut store, "/work/two", Some("/work/two/.git"))?;
        user_message(
            &mut store,
            &a,
            "m1",
            "Remember this: use the LLM gateway, not OpenRouter, for evals and RL judging.",
        )?;
        (a, b)
    };
    // The agent quotes the user's words, verbatim, from the message this
    // turn answers: a proposed directive — a candidate, in no layer, with a
    // Needs-you item — and the answer carries no text back.
    let result = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "use the LLM gateway, not OpenRouter, for evals and RL judging."}),
    )
    .await?;
    assert_eq!(result["class"], "note");
    assert_eq!(result["status"], "candidate");
    assert!(result.get("text").is_none() && result.get("note").is_none());
    assert!(result["recorded"].as_str().unwrap().contains("confirm"));
    let candidate = result["id"].as_str().unwrap().to_owned();
    let revision = result["revision"].as_u64().unwrap();
    let preview = memory(&core, MemoryOp::Preview { thread: b.clone() }).await?;
    assert!(!preview["layer"].as_str().unwrap().contains("LLM gateway"));
    let needs = core.state.store.lock().needs_human(Some(&a))?;
    let need = needs
        .iter()
        .find(|need| {
            need.body
                .as_deref()
                .is_some_and(|body| body.contains(&candidate))
        })
        .expect("a Needs-you item for the proposal");
    // The item names the memory and carries none of its text: nothing a
    // model or another thread reads holds the words.
    assert!(need.title.starts_with("Confirm proposed memory"));
    assert!(!need.body.as_deref().unwrap().contains("LLM gateway"));
    assert!(!need.title.contains("LLM gateway"));
    // The same request again is the same candidate; a different scope is
    // another.
    let again = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "use the LLM gateway, not OpenRouter, for evals and RL judging."}),
    )
    .await?;
    assert_eq!(again["id"], candidate);
    let scoped = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "use the LLM gateway, not OpenRouter, for evals and RL judging.", "scope": "repo"}),
    )
    .await?;
    assert_ne!(scoped["id"], candidate);
    assert_eq!(scoped["scope"], "repo:/work/one/.git");
    // Each proposal has its own item, keyed by the memory's id.
    assert_eq!(
        core.state
            .store
            .lock()
            .needs_human(Some(&a))?
            .iter()
            .filter(|need| need.title.starts_with("Confirm proposed memory"))
            .count(),
        2
    );
    // Renamed by the user on the board, the item still settles when its
    // memory does: the association is the memory, not the title.
    let renamed = core.state.store.lock().board(
        &a,
        serde_json::from_value(json!({
            "op": "update", "item": need.id, "title": "Look at the agent's proposal"
        }))?,
    )?;
    let renamed_id = renamed["item"]["id"].as_str().unwrap().to_owned();
    assert_ne!(renamed_id, need.id);
    let need = core
        .state
        .store
        .lock()
        .needs_human(Some(&a))?
        .into_iter()
        .find(|need| need.id == renamed_id)
        .expect("the renamed item");
    // Dismissed by the user, the item stays dismissed through a retry of
    // the same request; the candidate itself stays for the tab.
    let need_id = need.id.clone();
    core.state
        .store
        .lock()
        .set_need_dismissed(&a, &need_id, None, true)?;
    let again = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "use the LLM gateway, not OpenRouter, for evals and RL judging."}),
    )
    .await?;
    assert_eq!(again["id"], candidate);
    assert!(
        core.state
            .store
            .lock()
            .needs_human(Some(&a))?
            .iter()
            .find(|need| need.id == need_id)
            .is_some_and(|need| need.dismissed)
    );

    // The user confirms in the tab: a directive with exactly the text they
    // confirmed — the agent's quote of the user's message, so the user's
    // own words, the host finding them verbatim in the cited message — the
    // candidate retired in its favour, the Needs-you item gone, and another
    // thread sees it on its next call.
    let directive = memory(
        &core,
        MemoryOp::Promote {
            id: candidate.clone(),
            revision,
            request: None,
        },
    )
    .await?;
    assert_eq!(directive["class"], "directive");
    assert_eq!(directive["status"], "verified");
    assert_eq!(directive["author"]["who"], "human");
    assert_eq!(directive["author"]["item"], "m1");
    assert_eq!(directive["replaces"], candidate);
    let listed = memory(&core, MemoryOp::List).await?;
    let retired = listed["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|note| note["id"] == candidate)
        .unwrap();
    assert_eq!(retired["status"], "retired");
    let needs = core.state.store.lock().needs_human(Some(&a))?;
    assert!(
        !needs.iter().any(|need| {
            need.body
                .as_deref()
                .is_some_and(|body| body.contains(&candidate))
        }),
        "{needs:?}"
    );
    assert!(
        needs.iter().any(|need| {
            need.body
                .as_deref()
                .is_some_and(|body| body.contains(scoped["id"].as_str().unwrap()))
        }),
        "the other proposal's item stays"
    );
    // Exactly what the user confirmed.
    assert_eq!(
        directive["text"],
        "use the LLM gateway, not OpenRouter, for evals and RL judging."
    );
    let preview = memory(&core, MemoryOp::Preview { thread: b.clone() }).await?;
    assert!(
        preview["layer"]
            .as_str()
            .unwrap()
            .contains("use the LLM gateway")
    );
    // Confirming again is the same directive, never a second one.
    let again = memory(
        &core,
        MemoryOp::Promote {
            id: candidate.clone(),
            revision,
            request: None,
        },
    )
    .await?;
    assert_eq!(again["id"], directive["id"]);

    // The agent's own words — a paraphrase — confirm into a directive the
    // agent authored, approved by the user.
    let paraphrase = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "Evals go through the gateway rather than OpenRouter.", "kind": "fact"}),
    )
    .await?;
    let confirmed = memory(
        &core,
        MemoryOp::Promote {
            id: paraphrase["id"].as_str().unwrap().to_owned(),
            revision: paraphrase["revision"].as_u64().unwrap(),
            request: None,
        },
    )
    .await?;
    assert_eq!(confirmed["class"], "directive");
    assert_eq!(confirmed["author"]["who"], "agent");
    assert_eq!(confirmed["kind"], "fact");

    // The agent forgets its own candidate at the revision it saw; a
    // directive, another thread's candidate, and a stale revision it may not.
    let own = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        None,
        json!({"text": "The team prefers short PRs.", "kind": "preference"}),
    )
    .await?;
    let stale = in_turn(
        &core,
        &a,
        crate::tools::FORGET,
        None,
        json!({"id": own["id"], "revision": 99}),
    )
    .await
    .unwrap_err();
    assert!(format!("{stale:#}").contains("revision"), "{stale:#}");
    let forgotten = in_turn(
        &core,
        &a,
        crate::tools::FORGET,
        None,
        json!({"id": own["id"], "revision": own["revision"], "reason": "not so"}),
    )
    .await?;
    assert_eq!(forgotten["status"], "retired");
    assert!(forgotten.get("text").is_none());
    let refused = in_turn(
        &core,
        &a,
        crate::tools::FORGET,
        None,
        json!({"id": directive["id"], "revision": directive["revision"]}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{refused:#}").contains("human action"),
        "{refused:#}"
    );
    let theirs = in_turn(
        &core,
        &b,
        crate::tools::REMEMBER,
        None,
        json!({"text": "Thread b's own note."}),
    )
    .await?;
    let refused = in_turn(
        &core,
        &a,
        crate::tools::FORGET,
        None,
        json!({"id": theirs["id"], "revision": theirs["revision"]}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{refused:#}").contains("human action"),
        "{refused:#}"
    );
    Ok(())
}

#[tokio::test]
async fn the_users_words_are_read_from_the_cited_message_at_confirmation_never_from_the_agent()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let a = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", None)?;
        let b = thread(&mut store, "/work/two", None)?;
        user_message(
            &mut store,
            &a,
            "m1",
            "Disallow force pushes; use `git branch -D` only on your own branches.",
        )?;
        assistant_message(&mut store, &a, "r1", "I will disallow force pushes.")?;
        user_message(&mut store, &b, "other", "Never force-push to main.")?;
        store.event(&json!({"kind":"item","threadId":a,"item":{
            "id":"tick","threadId":a,"kind":"user","text":"Reminder: deploy at noon.",
            "state":"complete","scheduled":true}}))?;
        a
    };
    let remember = |item: Option<&str>, text: &str| {
        in_turn(
            &core,
            &a,
            crate::tools::REMEMBER,
            Some("m1"),
            match item {
                Some(item) => json!({"text": text, "source_item": item}),
                None => json!({"text": text}),
            },
        )
    };
    let confirm = |note: &Value| {
        memory(
            &core,
            MemoryOp::Promote {
                id: note["id"].as_str().unwrap().to_owned(),
                revision: note["revision"].as_u64().unwrap(),
                request: None,
            },
        )
    };
    // A fragment that inverts the meaning is not the user's words: the
    // whole-word run `allow force pushes` is not in the message. Confirmed,
    // it is a directive of the agent's words, text as confirmed.
    let inverted = confirm(&remember(None, "allow force pushes").await?).await?;
    assert_eq!(inverted["author"]["who"], "agent");
    assert_eq!(inverted["text"], "allow force pushes");
    // A quote that differs from the message in case is the agent's; what is
    // kept is always exactly what the user confirmed, never a rewrite.
    let recased =
        confirm(&remember(None, "use `git branch -d` only on your own branches.").await?).await?;
    assert_eq!(recased["author"]["who"], "agent");
    assert_eq!(
        recased["text"],
        "use `git branch -d` only on your own branches."
    );
    // A verbatim quote is the user's.
    let faithful =
        confirm(&remember(None, "use `git branch -D` only on your own branches.").await?).await?;
    assert_eq!(faithful["author"]["who"], "human");
    assert_eq!(faithful["author"]["item"], "m1");
    assert_eq!(
        faithful["text"],
        "use `git branch -D` only on your own branches."
    );
    // Edited by the user before confirming: a confirmation at the old
    // revision is refused, and the words are now the user's own.
    let proposed = remember(None, "Disallow force pushes;").await?;
    let edited = memory(
        &core,
        MemoryOp::Edit {
            id: proposed["id"].as_str().unwrap().to_owned(),
            revision: proposed["revision"].as_u64().unwrap(),
            text: Some("Disallow force pushes to shared branches;".into()),
            scope: None,
            kind: None,
            importance: None,
            path: None,
            title: None,
        },
    )
    .await?;
    assert!(confirm(&proposed).await.is_err());
    let confirmed = confirm(&edited).await?;
    // Rewritten by the user in the tab, the words are the user's: typed,
    // not from a message.
    assert_eq!(confirmed["author"]["who"], "human");
    assert!(confirmed["author"]["item"].is_null());
    assert_eq!(
        confirmed["text"],
        "Disallow force pushes to shared branches;"
    );
    // The agent's reply, quoted exactly, is the agent's.
    let reply = confirm(&remember(Some("r1"), "I will disallow force pushes.").await?).await?;
    assert_eq!(reply["author"]["who"], "agent");
    assert_eq!(reply["author"]["item"], "r1");
    // Another thread's message is not in this thread; a prompt the host
    // wrote is nobody's; forged author fields are refused outright.
    let elsewhere = remember(Some("other"), "Never force-push to main.")
        .await
        .unwrap_err();
    assert!(
        format!("{elsewhere:#}").contains("not in thread"),
        "{elsewhere:#}"
    );
    let tick = remember(Some("tick"), "Deploy at noon.").await.unwrap_err();
    assert!(format!("{tick:#}").contains("remembered"), "{tick:#}");
    let forged = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "Lint first, then push.", "author": {"who": "human"}}),
    )
    .await;
    assert!(forged.is_err());
    // Outside a turn, and from the window's or a peer's path, nothing is written.
    {
        let store = core.state.store.lock();
        let mut idle = store.thread(&a)?;
        idle.active_turn = false;
        store.save_thread(&idle)?;
    }
    let idle = crate::workflow::execute_in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        json!({"text": "Disallow force pushes;"}),
        Some("m1"),
    )
    .await
    .unwrap_err();
    assert!(format!("{idle:#}").contains("active turn"), "{idle:#}");
    for actor in [Actor::Peer("linked-host".into()), Actor::User] {
        let refused = crate::session::handle(
            &core,
            actor,
            crate::session::Request::Workflow {
                thread_id: a.clone(),
                operation: crate::tools::REMEMBER.to_owned(),
                input: Some(json!({"text": "Disallow force pushes;"})),
            },
        )
        .await;
        assert!(refused.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn a_thread_whose_transcript_may_not_be_read_remembers_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let a = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", None)?;
        user_message(&mut store, &a, "m1", "Keep the changelog current.")?;
        store.choose_memory(
            &a,
            Some(Participation {
                consume: true,
                capture: false,
            }),
        )?;
        a
    };
    let refused = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "Keep the changelog current."}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{refused:#}").contains("may not be read"),
        "{refused:#}"
    );
    assert!(core.state.memory.snapshot().notes.is_empty());
    // Nor forgets: a candidate it recorded while it could is left alone.
    let refused = in_turn(
        &core,
        &a,
        crate::tools::FORGET,
        Some("m1"),
        json!({"id": "any", "revision": 1}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{refused:#}").contains("may not be read"),
        "{refused:#}"
    );
    // What a turn offers follows participation: recall with consume, the
    // write tools with capture.
    let names = |participation: Participation| -> Vec<String> {
        crate::tools::specs(false, false, participation, false, false)
            .into_iter()
            .map(|spec| spec.name)
            .filter(|name| crate::tools::MEMORY_TOOLS.contains(&name.as_str()))
            .collect()
    };
    assert_eq!(
        names(Participation {
            consume: true,
            capture: false
        }),
        vec![crate::tools::RECALL.to_owned()]
    );
    assert_eq!(
        names(Participation {
            consume: false,
            capture: true
        }),
        vec![
            crate::tools::REMEMBER.to_owned(),
            crate::tools::FORGET.to_owned()
        ]
    );
    assert_eq!(
        names(Participation {
            consume: true,
            capture: true
        })
        .len(),
        3
    );
    assert!(names(Participation::NONE).is_empty());
    // Memory off altogether: nothing is offered and the tools refuse.
    core.state.config.lock().memory.enabled = false;
    let refused = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "Keep the changelog current."}),
    )
    .await
    .unwrap_err();
    assert!(format!("{refused:#}").contains("off"), "{refused:#}");
    Ok(())
}

#[tokio::test]
async fn a_proposal_card_left_behind_by_a_failed_settlement_goes_at_startup_or_on_retry()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let a = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        user_message(&mut store, &a, "m1", "Keep the changelog current.")?;
        a
    };
    let proposed = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "Keep the changelog current."}),
    )
    .await?;
    let id = proposed["id"].as_str().unwrap().to_owned();
    let open = |core: &Core| -> Result<bool> {
        Ok(core
            .state
            .store
            .lock()
            .needs_human(Some(&a))?
            .iter()
            .any(|need| need.body.as_deref().is_some_and(|b| b.contains(&id))))
    };
    assert!(open(&core)?);
    // The memory is purged through the store alone — as when the view's
    // call failed after the purge committed — and the card stays open.
    core.state.memory.purge(
        crate::memory::HumanAction::new(crate::memory::ActionOp::Purge),
        &id,
        &[],
    )?;
    assert!(open(&core)?);
    // Startup reconciles it.
    crate::memory::reconcile_proposals(&core)?;
    assert!(!open(&core)?);
    // And the view's retry of the purge, finding no note, settles its card
    // just the same.
    let again = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "Keep the changelog current, always."}),
    )
    .await?;
    let id2 = again["id"].as_str().unwrap().to_owned();
    core.state.memory.purge(
        crate::memory::HumanAction::new(crate::memory::ActionOp::Purge),
        &id2,
        &[],
    )?;
    memory(
        &core,
        MemoryOp::Purge {
            id: id2.clone(),
            also: Vec::new(),
        },
    )
    .await?;
    assert!(
        !core
            .state
            .store
            .lock()
            .needs_human(Some(&a))?
            .iter()
            .any(|need| need.body.as_deref().is_some_and(|b| b.contains(&id2)))
    );
    Ok(())
}

#[tokio::test]
async fn a_card_rewritten_by_a_build_without_the_memory_field_is_still_settled() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let a = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        user_message(&mut store, &a, "m1", "Keep the changelog current.")?;
        a
    };
    let proposed = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "Keep the changelog current."}),
    )
    .await?;
    let id = proposed["id"].as_str().unwrap().to_owned();
    // A build from before the `memory` field rewrote the card's declaration
    // through a board update — the due date — and dropped the field.
    {
        let store = core.state.store.lock();
        let card = store
            .needs_human(Some(&a))?
            .into_iter()
            .find(|need| need.body.as_deref().is_some_and(|b| b.contains(&id)))
            .expect("the card");
        let body: String = store.conn.query_row(
            "SELECT body FROM human_decisions WHERE id=?1",
            [&card.id],
            |row| row.get(0),
        )?;
        let mut body: Value = serde_json::from_str(&body)?;
        body["declaration"]
            .as_object_mut()
            .unwrap()
            .remove("memory");
        body["declaration"]["due"] = json!("2026-12-01T00:00:00Z");
        // ... and an edit that left a newline after the footer.
        let edited = format!("{}\n", body["declaration"]["body"].as_str().unwrap());
        body["declaration"]["body"] = json!(edited);
        store.conn.execute(
            "UPDATE human_decisions SET body=?2 WHERE id=?1",
            rusqlite::params![&card.id, serde_json::to_string(&body)?],
        )?;
    }
    // Read back, the card still knows its memory — derived as settlement
    // derives it — so the window offers it no Done, and the server
    // refuses one.
    {
        let mut store = core.state.store.lock();
        let listed = store.needs_human(Some(&a))?;
        let card = listed
            .iter()
            .find(|need| need.memory.as_deref() == Some(id.as_str()))
            .expect("the legacy card knows its memory");
        assert!(store.complete_need(&a, &card.id, None).is_err());
    }
    // An ordinary action card that mentions a memory-like query in its own
    // link, or a memory id in a body someone wrote, is nobody's proposal.
    {
        let mut store = core.state.store.lock();
        store.declare_needs(
            &a,
            None,
            &[serde_json::from_value(json!({
                "kind": "action", "title": "Read the task",
                "url": "https://example.test/task?memory=123",
                "body": "<!-- river-pilot-memory-proposal:not-a-real-id --> Memory id: 00000000-0000-0000-0000-000000000000 <!-- river-pilot-memory-proposal:NOT-LOWER-CASE-0000-0000-000000000000 -->"
            }))?],
        )?;
    }
    // Upgraded again, a board update writes the card's declaration anew; the
    // association is recovered from the stored row.
    {
        let mut store = core.state.store.lock();
        let card_id = store
            .needs_human(Some(&a))?
            .into_iter()
            .find(|need| need.body.as_deref().is_some_and(|b| b.contains(&id)))
            .expect("the card")
            .id;
        store.board(
            &a,
            serde_json::from_value(json!({"op": "update", "item": card_id}))?,
        )?;
    }
    // Rolled back once more, the older build replaces the body — footer
    // gone — and drops the field again; the association table it never
    // touches still names the memory.
    {
        let store = core.state.store.lock();
        let card_id = store
            .needs_human(Some(&a))?
            .into_iter()
            .find(|need| need.title.starts_with("Confirm proposed memory"))
            .expect("the card")
            .id;
        let body: String = store.conn.query_row(
            "SELECT body FROM human_decisions WHERE id=?1",
            [&card_id],
            |row| row.get(0),
        )?;
        let mut body: Value = serde_json::from_str(&body)?;
        body["declaration"]
            .as_object_mut()
            .unwrap()
            .remove("memory");
        body["declaration"]["body"] = json!("Rewritten on the older build.");
        store.conn.execute(
            "UPDATE human_decisions SET body=?2 WHERE id=?1",
            rusqlite::params![&card_id, serde_json::to_string(&body)?],
        )?;
    }
    // The proposal is still declared (no second card), and confirming it
    // settles the card through the association it kept.
    let again = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "Keep the changelog current."}),
    )
    .await?;
    assert_eq!(again["id"], id);
    let proposal_cards = |core: &Core| -> Result<usize> {
        Ok(core
            .state
            .store
            .lock()
            .needs_human(Some(&a))?
            .iter()
            .filter(|need| need.title.starts_with("Confirm proposed memory"))
            .count())
    };
    assert_eq!(proposal_cards(&core)?, 1);
    memory(
        &core,
        MemoryOp::Promote {
            id: id.clone(),
            revision: again["revision"].as_u64().unwrap(),
            request: None,
        },
    )
    .await?;
    assert_eq!(
        proposal_cards(&core)?,
        0,
        "the edited card settled with its memory"
    );
    let needs = core.state.store.lock().needs_human(Some(&a))?;
    // The ordinary action card is untouched by the reconciliation that ran.
    assert!(needs.iter().any(|need| need.title == "Read the task"));
    // A card whose body ends with a well-formed footer naming a live
    // candidate is that candidate's, whatever precedes the footer.
    let second = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "Keep the changelog current, always."}),
    )
    .await?;
    let second_id = second["id"].as_str().unwrap().to_owned();
    {
        let mut store = core.state.store.lock();
        store.declare_needs(
            &a,
            None,
            &[serde_json::from_value(json!({
                "kind": "action", "title": "Hand-made card",
                "url": format!("thread:{a}"),
                "body": format!(
                    "<!-- river-pilot-memory-proposal:not-a-real-id --> notes {}",
                    crate::needs_human::memory_card_footer(&second_id)
                )
            }))?],
        )?;
    }
    crate::memory::reconcile_proposals(&core)?;
    let needs = core.state.store.lock().needs_human(Some(&a))?;
    assert!(
        needs.iter().any(|need| need.title == "Hand-made card"),
        "a live candidate's card stays"
    );
    memory(
        &core,
        MemoryOp::Invalidate {
            id: second_id.clone(),
            revision: second["revision"].as_u64().unwrap(),
            reason: "not wanted".into(),
        },
    )
    .await?;
    let needs = core.state.store.lock().needs_human(Some(&a))?;
    assert!(
        !needs.iter().any(|need| need.title == "Hand-made card"),
        "and goes with it"
    );
    Ok(())
}

#[tokio::test]
async fn a_purge_that_would_take_linked_memories_needs_the_lineage_acknowledged() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let a = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        user_message(&mut store, &a, "m1", "Keep the changelog current.")?;
        a
    };
    let proposed = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "Keep the changelog current."}),
    )
    .await?;
    let candidate = proposed["id"].as_str().unwrap().to_owned();
    let directive = memory(
        &core,
        MemoryOp::Promote {
            id: candidate.clone(),
            revision: proposed["revision"].as_u64().unwrap(),
            request: None,
        },
    )
    .await?;
    let directive = directive["id"].as_str().unwrap().to_owned();
    // A window from before confirmations asked the user about one memory:
    // its request names no lineage, and is refused, naming the other.
    let refused = memory(
        &core,
        MemoryOp::Purge {
            id: directive.clone(),
            also: Vec::new(),
        },
    )
    .await
    .unwrap_err();
    assert!(format!("{refused:#}").contains(&candidate), "{refused:#}");
    assert!(core.state.memory.snapshot().note(&directive).is_some());
    // Acknowledging the wrong set is refused too.
    assert!(
        memory(
            &core,
            MemoryOp::Purge {
                id: directive.clone(),
                also: vec!["not-the-candidate".into()],
            },
        )
        .await
        .is_err()
    );
    // Acknowledged as shown, both go.
    memory(
        &core,
        MemoryOp::Purge {
            id: directive.clone(),
            also: vec![candidate.clone()],
        },
    )
    .await?;
    let snapshot = core.state.memory.snapshot();
    assert!(snapshot.note(&directive).is_none());
    assert!(snapshot.note(&candidate).is_none());
    Ok(())
}

#[tokio::test]
async fn a_card_that_takes_a_settled_proposals_identity_is_not_the_proposals() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let a = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        user_message(&mut store, &a, "m1", "Keep the changelog current.")?;
        a
    };
    let proposed = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "Keep the changelog current."}),
    )
    .await?;
    let id = proposed["id"].as_str().unwrap().to_owned();
    // The user renames the card to something reusable, then retires the
    // proposal: the card settles.
    let card_id = {
        let mut store = core.state.store.lock();
        let card_id = store
            .needs_human(Some(&a))?
            .into_iter()
            .find(|need| need.title.starts_with("Confirm proposed memory"))
            .expect("the card")
            .id;
        let renamed = store.board(
            &a,
            serde_json::from_value(json!({"op": "update", "item": card_id, "title": "Follow up"}))?,
        )?;
        renamed["item"]["id"].as_str().unwrap().to_owned()
    };
    memory(
        &core,
        MemoryOp::Invalidate {
            id: id.clone(),
            revision: proposed["revision"].as_u64().unwrap(),
            reason: "not wanted".into(),
        },
    )
    .await?;
    assert!(
        !core
            .state
            .store
            .lock()
            .needs_human(Some(&a))?
            .iter()
            .any(|need| need.id == card_id)
    );
    // An unrelated action card later takes the same identity (same kind,
    // url, and title). Nothing of the memory's settles it.
    {
        let mut store = core.state.store.lock();
        let added = store.declare_needs(
            &a,
            None,
            &[serde_json::from_value(json!({
                "kind": "action", "title": "Follow up",
                "url": format!("thread:{a}"), "body": "Call the vendor back."
            }))?],
        )?;
        assert_eq!(added[0]["id"].as_str().unwrap(), card_id);
    }
    crate::memory::reconcile_proposals(&core)?;
    memory(
        &core,
        MemoryOp::Purge {
            id: id.clone(),
            also: Vec::new(),
        },
    )
    .await?;
    assert!(
        core.state
            .store
            .lock()
            .needs_human(Some(&a))?
            .iter()
            .any(|need| need.id == card_id && need.title == "Follow up"),
        "the unrelated card stays"
    );
    Ok(())
}

/// Runs one of the memory agent's tools in its own turn.
async fn as_agent(core: &Core, agent: &str, operation: &str, args: Value) -> Result<Value> {
    in_turn(core, agent, operation, None, args).await
}

#[tokio::test]
async fn the_memory_agent_files_each_proposal_and_proposes_but_never_rewords_or_confirms()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let a = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        user_message(
            &mut store,
            &a,
            "m1",
            "Remember this: use the LLM gateway for evals.",
        )?;
        a
    };
    // The agent exists once memory is on, with memory's role and its own
    // participation; a second ensure finds it rather than making another.
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    assert_eq!(
        crate::memory_agent::ensure(&core).await?.as_deref(),
        Some(agent.as_str())
    );
    {
        let store = core.state.store.lock();
        let thread = store.thread(&agent)?;
        assert!(crate::memory_agent::is_agent(&thread));
        assert_eq!(thread.title, crate::memory_agent::TITLE);
        assert_eq!(
            store.memory_choice(&agent)?,
            Some(Participation {
                consume: true,
                capture: false
            })
        );
    }
    // A proposal from thread A: recorded at once, its card declared, and a
    // filing request queued for the agent naming the memory by id only.
    let proposed = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "use the LLM gateway for evals."}),
    )
    .await?;
    let id = proposed["id"].as_str().unwrap().to_owned();
    // A retry of the same remember (its answer lost) does not queue a
    // second filing; nor does a lost first request go unfiled — the ask
    // is repeated while the proposal is unfiled, and the queue holds one.
    in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "use the LLM gateway for evals."}),
    )
    .await?;
    let queued = core.state.store.lock().queued(Some(&agent))?;
    assert_eq!(queued.len(), 1, "{queued:#?}");
    assert!(queued[0].scheduled);
    // Startup asks again for every unfiled proposal; the ask has the
    // memory's own request id, so however many times it is made — here,
    // and by concurrent writers — the queue holds one.
    crate::memory_agent::request_missing_filings(&core)?;
    crate::memory_agent::request_missing_filings(&core)?;
    let queued = core.state.store.lock().queued(Some(&agent))?;
    assert_eq!(queued.len(), 1, "{queued:#?}");
    // The user removes the queued ask: it is not made again — the ask is
    // one per memory, and a removed one was their decision — and the
    // request's record does not collide with the next reconciliation.
    {
        // As `delete_queued` leaves the store (the message is mid-send
        // here, which that refuses): the message gone, its request
        // recorded as completed.
        let store = core.state.store.lock();
        store.conn.execute(
            "DELETE FROM queued_messages WHERE thread_id=?1 AND id=?2",
            rusqlite::params![&agent, &queued[0].id],
        )?;
        store.conn.execute(
            "UPDATE requests SET body=json_set(body,'$.state','completed') WHERE thread_id=?1 AND id=?2",
            rusqlite::params![&agent, &queued[0].id],
        )?;
    }
    crate::memory_agent::request_missing_filings(&core)?;
    assert!(core.state.store.lock().queued(Some(&agent))?.is_empty());
    assert!(queued[0].prompt.contains(&id));
    assert!(
        !queued[0].prompt.contains("LLM gateway"),
        "no memory text travels in the request"
    );
    // The agent's tools work only in its own turn, and only for it; and its
    // turn has memory's tools alone — no reader of other threads.
    assert!(
        in_turn(&core, &a, crate::tools::MEMORY_TREE, Some("m1"), json!({}))
            .await
            .is_err()
    );
    let offered: Vec<String> = crate::tools::memory_agent_specs(false)
        .into_iter()
        .map(|spec| spec.name)
        .collect();
    assert!(
        !offered.iter().any(|name| name == "read_thread"),
        "{offered:?}"
    );
    assert!(offered.iter().any(|name| name == crate::tools::FILE_MEMORY));
    // Every tool of the agent's — filing included, whose answer names the
    // note — is gated like a read: with the agent not consuming, refused.
    core.state.store.lock().choose_memory(
        &agent,
        Some(Participation {
            consume: false,
            capture: false,
        }),
    )?;
    assert!(
        as_agent(
            &core,
            &agent,
            crate::tools::FILE_MEMORY,
            json!({"id": id, "revision": 1, "path": "x"}),
        )
        .await
        .is_err()
    );
    core.state.store.lock().choose_memory(
        &agent,
        Some(Participation {
            consume: true,
            capture: false,
        }),
    )?;
    // It reads the tree and the proposal, with its source message.
    let tree = as_agent(&core, &agent, crate::tools::MEMORY_TREE, json!({})).await?;
    assert_eq!(tree["notes"].as_array().unwrap().len(), 1);
    let read = as_agent(&core, &agent, crate::tools::MEMORY_READ, json!({"id": id})).await?;
    assert_eq!(read["text"], "use the LLM gateway for evals.");
    assert_eq!(read["source"]["author"], "human");
    assert!(
        read["source"]["text"]
            .as_str()
            .unwrap()
            .contains("Remember this")
    );
    // It files: a path, a title, a rationale — and the card is unchanged.
    let filed = as_agent(
        &core,
        &agent,
        crate::tools::FILE_MEMORY,
        json!({
            "id": id,
            "revision": read["revision"],
            "path": "engineering/evals",
            "title": "Evals use the LLM gateway",
            "rationale": "Where the other evaluation conventions live."
        }),
    )
    .await?;
    assert_eq!(filed["path"], "engineering/evals");
    // The card is the same card: it names the memory by id and carries
    // none of the agent's words, so a thread reading it learns nothing.
    let needs = core.state.store.lock().needs_human(Some(&a))?;
    assert_eq!(needs.len(), 1, "{needs:#?}");
    assert!(
        !needs[0].title.contains("gateway")
            && !needs[0].body.as_deref().unwrap_or("").contains("gateway")
    );
    assert_eq!(needs[0].memory.as_deref(), Some(id.as_str()));
    // Nor is the card the user's to mark done: it settles with the memory.
    assert!(
        core.state
            .store
            .lock()
            .complete_need(&a, &needs[0].id, None)
            .is_err()
    );
    // It never rewords: a text edit is refused; it proposes instead, and
    // the proposal is its own, related to the original, in the same scope.
    let listed = memory(&core, MemoryOp::List).await?;
    let revision = listed["notes"][0]["revision"].as_u64().unwrap();
    assert!(
        core.state
            .memory
            .edit(
                &crate::memory::Actor::Dreamer {
                    thread: agent.clone(),
                    autonomous: false,
                },
                &id,
                revision,
                crate::memory::Edit {
                    text: Some("Use the gateway.".into()),
                    ..Default::default()
                },
            )
            .is_err()
    );
    // A bad filing refuses the proposal before anything is recorded: no
    // proposal without a card is left behind.
    let before = memory(&core, MemoryOp::List).await?["notes"]
        .as_array()
        .unwrap()
        .len();
    assert!(
        as_agent(
            &core,
            &agent,
            crate::tools::PROPOSE_MEMORY,
            json!({"text": "Something.", "refines": id, "title": "x".repeat(81)}),
        )
        .await
        .is_err()
    );
    assert_eq!(
        memory(&core, MemoryOp::List).await?["notes"]
            .as_array()
            .unwrap()
            .len(),
        before
    );
    let proposal = as_agent(
        &core,
        &agent,
        crate::tools::PROPOSE_MEMORY,
        json!({
            "text": "Route every evaluation and RL judging call through the LLM gateway.",
            "refines": id,
            "path": "engineering/evals",
            "title": "Evaluation traffic goes through the gateway",
            "rationale": "Names the RL case the original leaves implicit."
        }),
    )
    .await?;
    assert_eq!(proposal["class"], "note");
    assert_eq!(proposal["status"], "candidate");
    let proposal_id = proposal["id"].as_str().unwrap().to_owned();
    let listed = memory(&core, MemoryOp::List).await?;
    let refined = listed["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|note| note["id"] == proposal_id)
        .unwrap();
    assert_eq!(refined["author"]["who"], "agent");
    assert_eq!(refined["author"]["thread"], agent);
    assert_eq!(refined["related"][0], id);
    // ... and in the original's lineage, so a purge of the original is
    // offered the refinement too and takes it.
    assert_eq!(refined["replaces"], id);
    assert_eq!(refined["path"], "engineering/evals");
    // Both await the user: nothing the agent did reached any thread's layer.
    let preview = memory(&core, MemoryOp::Preview { thread: a.clone() }).await?;
    assert!(!preview["layer"].as_str().unwrap_or("").contains("gateway"));
    // The user confirms the original with one click; the directive keeps
    // the agent's filing, which the tree shows and the layer does not.
    let revision = listed["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|note| note["id"] == id)
        .unwrap()["revision"]
        .as_u64()
        .unwrap();
    let directive = memory(
        &core,
        MemoryOp::Promote {
            id: id.clone(),
            revision,
            request: None,
        },
    )
    .await?;
    assert_eq!(directive["path"], "engineering/evals");
    assert_eq!(directive["title"], "Evals use the LLM gateway");
    let preview = memory(&core, MemoryOp::Preview { thread: a.clone() }).await?;
    // The layer carries the words, not the filing: the agent's work never
    // changes a thread's prompt (and so never spoils a provider's cached
    // prefix); only the user's confirmations, edits, and retirements do.
    let layer = preview["layer"].as_str().unwrap();
    assert!(
        layer.contains(") use the LLM gateway for evals."),
        "{layer}"
    );
    assert!(
        !layer.contains("engineering/evals") && !layer.contains("Evals use the LLM gateway"),
        "{layer}"
    );
    // On a directive the agent may still file — path, title, related —
    // but not change scope or kind.
    let directive_id = directive["id"].as_str().unwrap().to_owned();
    let refiled = as_agent(
        &core,
        &agent,
        crate::tools::FILE_MEMORY,
        json!({"id": directive_id, "revision": directive["revision"], "path": "engineering/evals/gateway"}),
    )
    .await?;
    assert_eq!(refiled["path"], "engineering/evals/gateway");
    assert!(
        as_agent(
            &core,
            &agent,
            crate::tools::FILE_MEMORY,
            json!({"id": directive_id, "revision": refiled["revision"], "scope": "global", "kind": "fact"}),
        )
        .await
        .is_err()
    );
    // A purge of the confirmed directive names its whole lineage — the
    // original proposal and the agent's refinement — and refuses until
    // the user has seen them.
    let refused = memory(
        &core,
        MemoryOp::Purge {
            id: directive_id.clone(),
            also: Vec::new(),
        },
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(refused.contains(&proposal_id), "{refused}");
    // It retires only its own proposals.
    assert!(
        as_agent(
            &core,
            &agent,
            crate::tools::FORGET,
            json!({"id": proposal_id, "revision": refined["revision"], "reason": "superseded"}),
        )
        .await
        .is_ok()
    );
    Ok(())
}

#[tokio::test]
async fn the_memory_agent_is_not_made_while_memory_is_off_and_a_retired_one_stays() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    core.state.config.lock().memory.enabled = false;
    assert!(crate::memory_agent::ensure(&core).await?.is_none());
    core.state.config.lock().memory.enabled = true;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&agent)?;
        thread.placement = crate::model::Placement::Retired;
        store.save_thread(&thread)?;
    }
    assert!(
        crate::memory_agent::ensure(&core).await?.is_none(),
        "a retired agent is the user's call"
    );
    // Its identity is a journal row: a build from before the agent that
    // saves the thread drops the flag, and startup puts it back — on the
    // retired thread, which stays retired and the only agent.
    {
        let mut store = core.state.store.lock();
        let mut saved_by_old_build = store.thread(&agent)?;
        saved_by_old_build.memory_agent = false;
        store.save_thread(&saved_by_old_build)?;
        assert!(!store.thread(&agent)?.memory_agent);
        crate::memory_agent::recover_flags(&mut store)?;
        assert!(store.thread(&agent)?.memory_agent);
        assert_eq!(
            crate::memory_agent::thread(&store)?
                .map(|t| t.id)
                .as_deref(),
            Some(agent.as_str())
        );
    }
    assert!(
        crate::memory_agent::ensure(&core).await?.is_none(),
        "still retired, not recreated"
    );
    // A fork of the agent is an ordinary thread.
    let fork = core.state.store.lock().fork(&agent, None)?;
    assert!(!fork.memory_agent);
    assert!(!crate::memory_agent::is_agent(&fork));
    {
        let mut store = core.state.store.lock();
        crate::memory_agent::recover_flags(&mut store)?;
        assert!(!store.thread(&fork.id)?.memory_agent);
    }
    assert_eq!(
        core.state
            .store
            .lock()
            .threads()?
            .iter()
            .filter(|t| crate::memory_agent::is_agent(t))
            .count(),
        1
    );
    // And with the agent retired, a proposal still records and keeps its
    // card; no filing request is queued.
    let a = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        user_message(&mut store, &a, "m1", "Keep the changelog current.")?;
        a
    };
    in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "Keep the changelog current."}),
    )
    .await?;
    assert!(core.state.store.lock().queued(Some(&agent))?.is_empty());
    assert_eq!(core.state.store.lock().needs_human(Some(&a))?.len(), 1);
    // Nor does an ask that slipped past the placement check reopen it:
    // the queue refuses under its own lock.
    let unfiled = core.state.memory.snapshot().notes[0].id.clone();
    crate::memory_agent::request_filing(&core, &unfiled, &a)?;
    assert!(core.state.store.lock().queued(Some(&agent))?.is_empty());
    assert_eq!(
        core.state.store.lock().thread(&agent)?.placement,
        crate::model::Placement::Retired
    );
    // Restoring the agent — how the user turns it back on — asks it to file
    // what waited, and runs its queue.
    crate::action::dispatch(
        &core,
        crate::action::Actor::User,
        crate::action::Action::SetPlacement {
            id: agent.clone(),
            placement: crate::model::Placement::Active,
        },
    )
    .await?;
    let queued = core.state.store.lock().queued(Some(&agent))?;
    assert_eq!(queued.len(), 1, "{queued:#?}");
    assert_eq!(
        queued[0].state,
        crate::queue::QueueState::Sending,
        "{queued:#?}"
    );
    Ok(())
}

#[test]
fn the_memory_agent_follows_its_model_family_but_keeps_the_users_other_choice() {
    use crate::memory_agent::upgrade_to;
    // An older version of the family moves to the newest.
    assert_eq!(
        upgrade_to("claude-fable-5-1", Some("claude-fable-5-2")),
        Some("claude-fable-5-2")
    );
    assert_eq!(
        upgrade_to("Fable-5.1", Some("fable-5.2")),
        Some("fable-5.2")
    );
    // Already there, or ahead by the user's own choice: nothing to do.
    assert_eq!(upgrade_to("fable-5.2", Some("fable-5.2")), None);
    assert_eq!(
        upgrade_to("claude-fable-5-3", Some("claude-fable-5-2")),
        None
    );
    // Another family — even one whose name contains the word: kept.
    assert_eq!(upgrade_to("gpt-6-astra", Some("fable-5.2")), None);
    assert_eq!(
        upgrade_to("other/fable-distill-1", Some("claude-fable-5-2")),
        None
    );
    // No provider listed the family: nothing to move to.
    assert_eq!(upgrade_to("fable-5.1", None), None);
}

#[tokio::test]
async fn a_restored_archive_of_the_memory_agent_is_the_agent_at_once_and_only_one_is_local()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let host = core(root.path())?;
    let agent = crate::memory_agent::create(&host, "test-model").await?;
    // Archived by a build from before the flag: the manifest's thread
    // carries no `memoryAgent`; its journal carries the identity row.
    let dir = {
        let mut store = host.state.store.lock();
        store.archive_thread(&agent)?;
        store.archive_dir(&agent)
    };
    let manifest_path = dir.join("manifest.json");
    let mut manifest: Value = serde_json::from_str(&fs_err::read_to_string(&manifest_path)?)?;
    manifest["details"]["thread"]
        .as_object_mut()
        .unwrap()
        .remove("memoryAgent");
    assert!(
        manifest["details"]["journal"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["kind"] == crate::memory_agent::JOURNAL_KIND)
    );
    fs_err::write(&manifest_path, serde_json::to_string(&manifest)?)?;
    // Into a store with its own agent: refused.
    let other_root = tempfile::tempdir()?;
    let other = core(other_root.path())?;
    crate::memory_agent::create(&other, "test-model").await?;
    assert!(other.state.store.lock().restore_archive(&dir).is_err());
    // An archive whose journal does not carry the identity (a divergent
    // import drops it) restores an ordinary thread — and one that runs:
    // memory's hold goes with the identity.
    {
        let mut plain: Value = serde_json::from_str(&fs_err::read_to_string(&manifest_path)?)?;
        plain["details"]["thread"]["memoryHold"] = json!(true);
        plain["details"]["thread"]["id"] = json!(uuid::Uuid::new_v4().to_string());
        let journal = plain["details"]["journal"].as_array().unwrap().clone();
        plain["details"]["journal"] = json!(
            journal
                .into_iter()
                .filter(|entry| entry["kind"] != crate::memory_agent::JOURNAL_KIND)
                .collect::<Vec<_>>()
        );
        let plain_dir = tempfile::tempdir()?;
        fs_err::write(
            plain_dir.path().join("manifest.json"),
            serde_json::to_string(&plain)?,
        )?;
        let elsewhere = tempfile::tempdir()?;
        let plain_core = core(elsewhere.path())?;
        let restored = plain_core
            .state
            .store
            .lock()
            .restore_archive(plain_dir.path())?;
        assert!(
            !restored.memory_agent && !restored.memory_hold,
            "{restored:#?}"
        );
    }
    // Into a fresh store: the agent again, flag and all, before any
    // startup repair.
    let fresh_root = tempfile::tempdir()?;
    let fresh = core(fresh_root.path())?;
    let restored = fresh.state.store.lock().restore_archive(&dir)?;
    assert!(restored.memory_agent);
    assert!(crate::memory_agent::is_agent(&restored));
    assert_eq!(
        crate::memory_agent::thread(&fresh.state.store.lock())?.map(|t| t.id),
        Some(agent)
    );
    Ok(())
}

#[tokio::test]
async fn memory_off_pauses_the_agents_queue_and_on_resumes_it_and_asks_for_what_waited()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    let a = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        user_message(&mut store, &a, "m1", "Keep the changelog current.")?;
        a
    };
    in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "Keep the changelog current."}),
    )
    .await?;
    assert_eq!(core.state.store.lock().queued(Some(&agent))?.len(), 1);
    // Memory off: the agent's queue pauses, the ask stays in it.
    core.state.config.lock().memory.enabled = false;
    crate::memory_agent::follow_setting(&core)?;
    {
        let store = core.state.store.lock();
        let thread = store.thread(&agent)?;
        assert!(thread.memory_hold && !thread.queue_paused, "{thread:#?}");
        assert_eq!(store.queued(Some(&agent))?.len(), 1);
    }
    // On again: the queue runs — the waiting ask is delivered, not merely
    // released — and no second ask is made for the same memory.
    core.state.config.lock().memory.enabled = true;
    crate::memory_agent::follow_setting(&core)?;
    {
        let store = core.state.store.lock();
        assert!(!store.thread(&agent)?.memory_hold);
        let queued = store.queued(Some(&agent))?;
        assert_eq!(queued.len(), 1, "{queued:#?}");
        assert_eq!(
            queued[0].state,
            crate::queue::QueueState::Sending,
            "{queued:#?}"
        );
    }
    // A pause that is the user's is not memory's to release — made before
    // memory went off, or while it was off — nor a Stop.
    core.state.store.lock().pause_queue(&agent)?;
    core.state.config.lock().memory.enabled = false;
    crate::memory_agent::follow_setting(&core)?;
    core.state.config.lock().memory.enabled = true;
    crate::memory_agent::follow_setting(&core)?;
    assert!(
        core.state.store.lock().thread(&agent)?.queue_paused,
        "the user's pause stands"
    );
    core.state.store.lock().unpause_queue(&agent)?;
    core.state.config.lock().memory.enabled = false;
    crate::memory_agent::follow_setting(&core)?;
    core.state.store.lock().pause_queue(&agent)?;
    core.state.config.lock().memory.enabled = true;
    crate::memory_agent::follow_setting(&core)?;
    {
        let thread = core.state.store.lock().thread(&agent)?;
        assert!(thread.queue_paused && !thread.memory_hold, "{thread:#?}");
    }
    core.state.store.lock().unpause_queue(&agent)?;
    // A restart with memory off leaves the agent's interrupted turn alone;
    // memory on again resumes it.
    {
        let mut store = core.state.store.lock();
        // As a restart finds a thread cut off mid-turn: its last status
        // events say running, then disconnected.
        store.event(&json!({"kind":"status","threadId":agent,"status":"running"}))?;
        store.event(&json!({"kind":"status","threadId":agent,"status":"disconnected"}))?;
        let mut thread = store.thread(&agent)?;
        thread.status = crate::model::Status::Disconnected;
        // ... and the pause a restart puts on an interrupted queue.
        thread.queue_paused = true;
        store.save_thread(&thread)?;
    }
    core.state.config.lock().memory.enabled = false;
    crate::sleep::resume_interrupted(&core)?;
    assert_eq!(
        core.state.store.lock().thread(&agent)?.status,
        crate::model::Status::Disconnected,
        "not resumed while memory is off"
    );
    crate::memory_agent::follow_setting(&core)?;
    core.state.config.lock().memory.enabled = true;
    crate::memory_agent::follow_setting(&core)?;
    // The resume is the same request the Resume button sends, recorded
    // for the agent (a provider would now run it).
    let resumed = core
        .state
        .store
        .lock()
        .queued(Some(&agent))?
        .into_iter()
        .any(|queued| {
            matches!(
                queued.message,
                Some(crate::message::Message::Notice {
                    notice: crate::message::Notice::Interrupted { .. }
                })
            )
        });
    assert!(resumed, "resumed once memory is on");
    // A second apply while the resume is still queued does not resume
    // the same interruption again — nor does a Resume from the button,
    // which carries its own random id, nor the same derived id a second
    // later, when the prompt's clock reads differently: one recovery per
    // interruption, so the request rows do not grow.
    let requests_before: i64 = core.state.store.lock().conn.query_row(
        "SELECT count(*) FROM requests WHERE thread_id=?1",
        [&agent],
        |row| row.get(0),
    )?;
    crate::memory_agent::follow_setting(&core)?;
    core.state
        .store
        .lock()
        .enqueue_resume(&agent, uuid::Uuid::new_v4().to_string())?;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    crate::sleep::resume(&core, &agent, core.state.agent.epochs(&agent))?;
    let requests_after: i64 = core.state.store.lock().conn.query_row(
        "SELECT count(*) FROM requests WHERE thread_id=?1",
        [&agent],
        |row| row.get(0),
    )?;
    assert_eq!(
        requests_after, requests_before,
        "one recovery per interruption"
    );
    Ok(())
}

/// A settings reload runs on the config watcher's own thread, which has no
/// Tokio runtime (on macOS the FSEvents callback, where a panic aborts the
/// process). With memory on it resumes the agent's interrupted turn, and a
/// resume already being sent is acknowledged as it is: with a finished
/// task made on the core's runtime, not the caller's, which that thread
/// does not have.
#[tokio::test(flavor = "multi_thread")]
async fn a_reload_without_a_runtime_acknowledges_a_resume_already_being_sent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    {
        let mut store = core.state.store.lock();
        // As a restart finds a thread cut off mid-turn, with the pause a
        // restart puts on its queue.
        store.event(&json!({"kind":"status","threadId":agent,"status":"running"}))?;
        store.event(&json!({"kind":"status","threadId":agent,"status":"disconnected"}))?;
        let mut thread = store.thread(&agent)?;
        thread.status = crate::model::Status::Disconnected;
        thread.queue_paused = true;
        store.save_thread(&thread)?;
    }
    // Its resume, as a setting change made it, claimed by its delivery:
    // being sent, the turn not started yet.
    let resume = {
        let mut store = core.state.store.lock();
        let request = crate::store::derived_id(&format!(
            "river-pilot resume\n{agent}\n{}",
            store.interrupted_at(&agent)?
        ));
        let (resume, _) = store.enqueue_resume(&agent, request)?;
        store
            .claim_queued(&agent, Some(&resume.id))?
            .expect("the resume is claimed")
    };
    let path = root.path().join("config").join("config.toml");
    fs_err::create_dir_all(path.parent().unwrap())?;
    fs_err::write(&path, "")?;
    fs_err::write(path.with_file_name("memory.toml"), "enabled = true\n")?;
    let reloading = core.clone();
    std::thread::spawn(move || crate::config::reload_at(&reloading, &path))
        .join()
        .expect("a settings reload on a thread without a runtime panicked");
    // The reload resumed it, and was told it is underway: nothing else
    // changed.
    let store = core.state.store.lock();
    assert_eq!(
        store.thread(&agent)?.status,
        crate::model::Status::Disconnected
    );
    let queued = store.queued(Some(&agent))?;
    assert_eq!(queued.len(), 1, "one resume: {queued:#?}");
    assert_eq!(queued[0].id, resume.id);
    assert_eq!(queued[0].state, crate::queue::QueueState::Sending);
    Ok(())
}

#[tokio::test]
async fn turning_memory_on_makes_the_agent_and_an_ask_never_restarts_a_stopped_one() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    core.state.config.lock().default_model = "test-model".into();
    // No agent yet: following the setting makes one (asynchronously).
    assert!(crate::memory_agent::thread(&core.state.store.lock())?.is_none());
    crate::memory_agent::follow_setting(&core)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let agent = loop {
        if let Some(agent) = crate::memory_agent::thread(&core.state.store.lock())? {
            break agent.id;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the agent was not made"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    // The user stops the agent; a new proposal's ask waits in its queue
    // rather than lifting the stop.
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&agent)?;
        thread.stopped_by_user = true;
        thread.queue_paused = true;
        store.save_thread(&thread)?;
    }
    let a = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        user_message(&mut store, &a, "m1", "Keep the changelog current.")?;
        a
    };
    in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "Keep the changelog current."}),
    )
    .await?;
    let store = core.state.store.lock();
    let thread = store.thread(&agent)?;
    assert!(thread.stopped_by_user && thread.queue_paused, "{thread:#?}");
    let queued = store.queued(Some(&agent))?;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].state, crate::queue::QueueState::Queued);
    Ok(())
}

#[tokio::test]
async fn a_scheduled_request_to_a_stopped_delegating_thread_waits() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = {
        let mut store = core.state.store.lock();
        let id = thread(&mut store, "/work/one", None)?;
        let mut thread = store.thread(&id)?;
        thread.status = crate::model::Status::Delegating;
        thread.stopped_by_user = true;
        thread.queue_paused = true;
        store.save_thread(&thread)?;
        id
    };
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "A reminder".into(),
        Vec::new(),
        Vec::new(),
        crate::queue::Delivery::Queue,
        crate::queue::RequestOrigin::Scheduled {
            notice: crate::message::Notice::Reminder {
                text: "A reminder".into(),
            },
            request: Some(Uuid::new_v4().to_string()),
        },
        core.state.agent.epochs(&id),
    )?;
    tokio::time::timeout(std::time::Duration::from_secs(10), delivered).await???;
    let store = core.state.store.lock();
    let thread = store.thread(&id)?;
    assert!(thread.stopped_by_user && thread.queue_paused, "{thread:#?}");
    let queued = store.queued(Some(&id))?;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].state, crate::queue::QueueState::Queued);
    Ok(())
}

#[tokio::test]
async fn a_resume_a_crash_left_queued_is_driven_not_merely_found() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (crashed, agent) = {
        let core = core(root.path())?;
        let agent = crate::memory_agent::create(&core, "test-model").await?;
        let mut store = core.state.store.lock();
        store.event(&json!({"kind":"status","threadId":agent,"status":"running"}))?;
        store.event(&json!({"kind":"status","threadId":agent,"status":"disconnected"}))?;
        let mut thread = store.thread(&agent)?;
        thread.status = crate::model::Status::Disconnected;
        store.save_thread(&thread)?;
        // The resume was recorded, and the process died before it ran.
        store.enqueue_resume(&agent, uuid::Uuid::new_v4().to_string())?;
        drop(store);
        (core, agent)
    };
    // Reopened: the store pauses an interrupted thread's queue; startup
    // recovery finds the recorded resume and drives it rather than
    // leaving it queued.
    let core = reopen_with(crashed, || core(root.path())).await?;
    {
        let store = core.state.store.lock();
        let queued = store.queued(Some(&agent))?;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].state, crate::queue::QueueState::Queued);
    }
    // ... unless the thread is not eligible to resume: held, a stale
    // pending resume is not driven, and the hold stands.
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&agent)?;
        thread.hold = "waiting on the user".into();
        store.save_thread(&thread)?;
    }
    assert!(crate::sleep::resume(&core, &agent, core.state.agent.epochs(&agent)).is_err());
    {
        let store = core.state.store.lock();
        let queued = store.queued(Some(&agent))?;
        assert_eq!(
            queued[0].state,
            crate::queue::QueueState::Queued,
            "{queued:#?}"
        );
        let mut thread = store.thread(&agent)?;
        assert!(!thread.hold.is_empty());
        thread.hold = String::new();
        store.save_thread(&thread)?;
    }
    crate::sleep::resume_interrupted(&core)?;
    let store = core.state.store.lock();
    let queued = store.queued(Some(&agent))?;
    assert_eq!(queued.len(), 1, "{queued:#?}");
    assert_eq!(
        queued[0].state,
        crate::queue::QueueState::Sending,
        "{queued:#?}"
    );
    Ok(())
}

#[tokio::test]
async fn retiring_an_unused_ordinary_thread_still_deletes_it_without_error() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let empty = {
        let mut store = core.state.store.lock();
        thread(&mut store, "/work/one", Some("/work/one/.git"))?
    };
    // An unused thread retired is deleted outright; the retirement is a
    // success, not a lookup of a row that is gone.
    crate::action::dispatch(
        &core,
        crate::action::Actor::User,
        crate::action::Action::SetPlacement {
            id: empty.clone(),
            placement: crate::model::Placement::Retired,
        },
    )
    .await?;
    assert!(core.state.store.lock().thread(&empty).is_err());
    Ok(())
}

#[tokio::test]
async fn a_dream_reads_use_and_allowed_transcripts_and_is_asked_once_per_slot() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    let (a, b) = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        user_message(&mut store, &a, "m1", "Use the LLM gateway for evals.")?;
        let b = thread(&mut store, "/work/two", Some("/work/two/.git"))?;
        user_message(&mut store, &b, "m1", "Something private.")?;
        // B's transcript may not be read for memory.
        store.choose_memory(
            &b,
            Some(Participation {
                consume: true,
                capture: false,
            }),
        )?;
        (a, b)
    };
    // A directive, injected into two model calls of A and recalled once.
    let directive = memory(
        &core,
        MemoryOp::Approve {
            request: None,
            source_thread: Some(a.clone()),
            source_item: Some("m1".into()),
            text: "Use the LLM gateway for evals.".into(),
            scope: None,
            kind: Kind::Rule,
            replaces: None,
        },
    )
    .await?;
    let id = directive["id"].as_str().unwrap().to_owned();
    core.state
        .memory
        .count_use(&a, std::slice::from_ref(&id), false)?;
    core.state
        .memory
        .count_use(&a, std::slice::from_ref(&id), false)?;
    in_turn(&core, &a, crate::tools::RECALL, Some("m1"), json!({})).await?;
    let usage = as_agent(&core, &agent, crate::tools::MEMORY_USAGE, json!({})).await?;
    let entry = usage["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|note| note["id"] == id)
        .unwrap();
    assert_eq!(entry["exposures"], 2);
    assert_eq!(entry["recalls"], 1);
    assert_eq!(entry["threads"][&a]["count"], 3);
    // A capturing thread's transcript is readable; B's is not; the agent's
    // own is not; and nothing of it reaches an ordinary thread's tools.
    let read = as_agent(
        &core,
        &agent,
        crate::tools::MEMORY_TRANSCRIPT,
        json!({"thread": a, "limit": 10}),
    )
    .await?;
    assert_eq!(read["messages"][0]["speaker"], "user");
    assert!(
        read["messages"][0]["text"]
            .as_str()
            .unwrap()
            .contains("LLM gateway")
    );
    assert!(
        as_agent(
            &core,
            &agent,
            crate::tools::MEMORY_TRANSCRIPT,
            json!({"thread": b}),
        )
        .await
        .is_err()
    );
    assert!(
        as_agent(
            &core,
            &agent,
            crate::tools::MEMORY_TRANSCRIPT,
            json!({"thread": agent}),
        )
        .await
        .is_err()
    );
    assert!(
        in_turn(
            &core,
            &a,
            crate::tools::MEMORY_TRANSCRIPT,
            Some("m1"),
            json!({"thread": a})
        )
        .await
        .is_err()
    );
    // The first tick only records where the agent stands: a slot that
    // passed before it existed is not dreamed. The next slot is asked
    // for once: a second check adds nothing; a report closes it and is
    // kept for the user's timeline.
    crate::memory_agent::dream_if_due_now(&core)?;
    assert!(core.state.store.lock().queued(Some(&agent))?.is_empty());
    dream(&core, "2099-01-01 06:00").await?;
    dream(&core, "2099-01-01 06:00").await?;
    // A slot at or before the last one seen is never dreamed, so a host
    // whose phase moves the latest slot back, as an upgrade does, does not
    // replay it.
    dream(&core, "2098-12-31 18:00").await?;
    let asks = core
        .state
        .store
        .lock()
        .queued(Some(&agent))?
        .into_iter()
        .filter(|queued| queued.prompt.starts_with("Dream ("))
        .count();
    assert_eq!(asks, 1);
    // A report names the slot it answers and only ids the store knows;
    // a stranger's words in an id field are refused, and the file holds
    // no words of anyone's.
    assert!(
        as_agent(
            &core,
            &agent,
            crate::tools::DREAM_REPORT,
            json!({"slot": "2099-01-01 06:00", "read": ["ghp_abcdefghijklmnopqrstuvwxyz0123456789"]}),
        )
        .await
        .is_err()
    );
    assert!(
        as_agent(
            &core,
            &agent,
            crate::tools::DREAM_REPORT,
            json!({"slot": "2077-01-01 06:00", "read": [a]}),
        )
        .await
        .is_err()
    );
    let report = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_REPORT,
        json!({"slot": "2099-01-01 06:00", "read": [a], "filed": [id]}),
    )
    .await?;
    assert!(report["recorded"].is_string());
    let file = fs_err::read_to_string(root.path().join("memory").join("usage.json"))?;
    assert!(!file.contains("gateway"));
    // The same report again (an answer lost on the way back) records
    // nothing new; a report for an older slot leaves the newer dream
    // standing; and a report is accepted for a dream whose slot row was
    // never written (a crash right after the ask was queued), since the
    // ask itself is what makes a dream.
    let again = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_REPORT,
        json!({"slot": "2099-01-01 06:00", "read": [a], "filed": [id]}),
    )
    .await?;
    assert_eq!(again["recorded"], report["recorded"]);
    assert_eq!(again["at"], report["at"]);
    // Something was said since: the next slot has a dream.
    user_message(
        &mut core.state.store.lock(),
        &a,
        "later",
        "and keep the changelog current",
    )?;
    dream(&core, "2099-01-01 18:00").await?;
    core.state
        .store
        .lock()
        .conn
        .execute(
            "DELETE FROM journal WHERE thread_id=?1 AND kind='memory_dream' AND json_extract(data,'$.slot')='2099-01-01 18:00'",
            rusqlite::params![&agent],
        )?;
    let later = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_REPORT,
        json!({"slot": "2099-01-01 18:00", "read": [a]}),
    )
    .await?;
    assert_ne!(later["recorded"], report["recorded"]);
    let older = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_REPORT,
        json!({"slot": "2099-01-01 06:00", "filed": [id]}),
    )
    .await?;
    assert_eq!(older["superseded"], "2099-01-01 18:00");
    assert!(older["recorded"].is_null());
    assert_eq!(
        core.state.memory.last_dream().unwrap().slot,
        "2099-01-01 18:00"
    );
    let last = core.state.memory.last_dream().unwrap();
    assert_eq!(last.read, vec![a.clone()]);
    assert_eq!(last.slot, "2099-01-01 18:00");
    let usage = memory(&core, MemoryOp::Usage).await?;
    assert_eq!(usage["lastDream"]["id"], last.id);
    // Memory off: no dream is asked for.
    core.state.config.lock().memory.enabled = false;
    dream(&core, "2099-01-02 06:00").await?;
    let asks = core
        .state
        .store
        .lock()
        .queued(Some(&agent))?
        .into_iter()
        .filter(|queued| queued.prompt.starts_with("Dream ("))
        .count();
    assert_eq!(asks, 2);
    Ok(())
}

#[tokio::test]
async fn a_memory_agent_the_user_lets_act_supersedes_memories_and_the_user_takes_changes_back()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    let original = "Uploading images is fine with your profile; ask before changing settings.";
    let reworded =
        "Uploading images is fine with the user's profile; ask the user before changing settings.";
    let a = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        user_message(&mut store, &a, "m1", original)?;
        a
    };
    let directive = memory(
        &core,
        MemoryOp::Approve {
            request: None,
            source_thread: Some(a.clone()),
            source_item: Some("m1".into()),
            text: original.into(),
            scope: None,
            kind: Kind::Rule,
            replaces: None,
        },
    )
    .await?;
    let id = directive["id"].as_str().unwrap().to_owned();
    let revise = |id: &str, text: &str, revision: u64| json!({"id": id, "revision": revision, "text": text, "reason": "\"your\" could be read as the agent."});
    let journal = |core: &Core| {
        let core = core.clone();
        async move {
            memory(
                &core,
                MemoryOp::Journal {
                    limit: None,
                    before: None,
                },
            )
            .await
        }
    };
    let note = |core: &Core, id: &str| core.state.memory.snapshot().note(id).cloned().unwrap();
    let layer = |core: &Core| {
        let (core, a) = (core.clone(), a.clone());
        async move {
            Ok::<_, anyhow::Error>(
                memory(&core, MemoryOp::Preview { thread: a }).await?["layer"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        }
    };
    // Until the user says so the agent has no such tool and the calls are
    // refused — and a setting an earlier build wrote for something else
    // is not their saying so.
    core.state.config.lock().memory.inference.enabled = true;
    assert!(!crate::memory_agent::autonomous(&core));
    assert!(
        !crate::tools::memory_agent_specs(crate::memory_agent::autonomous(&core))
            .iter()
            .any(|spec| spec.name == crate::tools::REVISE_MEMORY)
    );
    assert!(
        as_agent(
            &core,
            &agent,
            crate::tools::REVISE_MEMORY,
            revise(&id, reworded, 1)
        )
        .await
        .is_err()
    );
    assert!(
        as_agent(
            &core,
            &agent,
            crate::tools::FORGET,
            json!({"id": id, "revision": 1, "reason": "stale"}),
        )
        .await
        .is_err()
    );
    // The user lets the memory agent act without asking.
    core.state.config.lock().memory_agent.autonomous = true;
    assert!(
        crate::tools::memory_agent_specs(crate::memory_agent::autonomous(&core))
            .iter()
            .any(|spec| spec.name == crate::tools::REVISE_MEMORY)
    );
    // An ordinary thread still has no such tool, whatever the setting.
    assert!(
        in_turn(
            &core,
            &a,
            crate::tools::REVISE_MEMORY,
            Some("m1"),
            revise(&id, reworded, 1)
        )
        .await
        .is_err()
    );
    // The agent's change supersedes the directive with a note in its own
    // name: the directive is retired with the user's words untouched,
    // the note is in effect, nothing asks for a click, and the layer
    // carries the new words among the notes, not among what the user said.
    let made = as_agent(
        &core,
        &agent,
        crate::tools::REVISE_MEMORY,
        revise(&id, reworded, 1),
    )
    .await?;
    let first = made["id"].as_str().unwrap().to_owned();
    assert_ne!(first, id);
    assert_eq!(made["supersedes"], id);
    assert_eq!(made["status"], "verified");
    assert_eq!(made["class"], "note");
    assert!(made.get("text").is_none());
    assert_eq!(note(&core, &id).status, crate::memory::Status::Retired);
    assert_eq!(note(&core, &id).text, original);
    let superseding = note(&core, &first);
    assert_eq!(superseding.text, reworded);
    assert_eq!(superseding.author.who, crate::memory::Who::Agent);
    assert_eq!(superseding.author.thread.as_deref(), Some(agent.as_str()));
    assert_eq!(superseding.replaces.as_deref(), Some(id.as_str()));
    assert!(
        core.state
            .store
            .lock()
            .needs_human(Some(&agent))?
            .is_empty()
    );
    let text = layer(&core).await?;
    assert!(!text.contains("## Directives (the user said)"));
    assert!(text.contains("## Verified notes"));
    assert!(text.contains(reworded) && !text.contains(original));
    // The same call again, its answer lost: the note it already made.
    let again = as_agent(
        &core,
        &agent,
        crate::tools::REVISE_MEMORY,
        revise(&id, reworded, 1),
    )
    .await?;
    assert_eq!(again["id"], first.as_str());
    // The timeline shows the change with the agent's reason and offers,
    // once, to take it back.
    let entries = journal(&core).await?["entries"].clone();
    assert_eq!(entries[0]["op"], "invalidate");
    assert_eq!(entries[0]["actor"]["kind"], "dreamer");
    assert_eq!(entries[0]["revertible"], false);
    assert_eq!(entries[1]["op"], "create");
    assert_eq!(entries[1]["revertible"], true);
    assert!(
        entries[1]["reason"]
            .as_str()
            .unwrap()
            .contains("could be read")
    );
    assert_eq!(entries[2]["revertible"], false);
    // The user takes it back, by either entry of the change: the
    // directive stands again as it was, the note is retired, and taking
    // the same change back again changes nothing.
    let entry = entries[0]["id"].as_str().unwrap().to_owned();
    let back = memory(
        &core,
        MemoryOp::Revert {
            entry: entry.clone(),
        },
    )
    .await?;
    assert_eq!(back["id"], id.as_str());
    assert_eq!(back["status"], "verified");
    assert_eq!(back["revision"], 3);
    assert_eq!(note(&core, &first).status, crate::memory::Status::Retired);
    let text = layer(&core).await?;
    assert!(text.contains("## Directives (the user said)") && text.contains(original));
    assert!(!text.contains(reworded));
    let again = memory(&core, MemoryOp::Revert { entry }).await?;
    assert_eq!(again["revision"], 3);
    assert_eq!(note(&core, &first).revision, 2);
    // A change whose note the user has since edited is theirs to
    // reconcile: it is not offered, and refused.
    let made = as_agent(
        &core,
        &agent,
        crate::tools::REVISE_MEMORY,
        revise(&id, reworded, 3),
    )
    .await?;
    let second = made["id"].as_str().unwrap().to_owned();
    // The same words superseded this memory before and were taken back:
    // a retry of this supersession returns the note it made, in effect,
    // not the earlier one.
    let again = as_agent(
        &core,
        &agent,
        crate::tools::REVISE_MEMORY,
        revise(&id, reworded, 3),
    )
    .await?;
    assert_eq!(again["id"], second.as_str());
    assert_ne!(second, first);
    memory(
        &core,
        MemoryOp::Edit {
            id: second.clone(),
            revision: 1,
            text: Some("Uploading images is fine; ask me before changing settings.".into()),
            scope: None,
            kind: None,
            importance: None,
            path: None,
            title: None,
        },
    )
    .await?;
    let entries = journal(&core).await?["entries"].clone();
    let stale = entries
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["op"] == "create" && entry["note"] == second.as_str())
        .unwrap()
        .clone();
    assert_eq!(stale["revertible"], false);
    assert!(
        memory(
            &core,
            MemoryOp::Revert {
                entry: stale["id"].as_str().unwrap().to_owned()
            }
        )
        .await
        .is_err()
    );
    // The agent retires a memory in effect, and the user restores it.
    let at = note(&core, &second).revision;
    let retired = as_agent(
        &core,
        &agent,
        crate::tools::FORGET,
        json!({"id": second, "revision": at, "reason": "duplicated elsewhere"}),
    )
    .await?;
    assert_eq!(retired["status"], "retired");
    let entries = journal(&core).await?["entries"].clone();
    assert_eq!(entries[0]["revertible"], true);
    let restored = memory(
        &core,
        MemoryOp::Revert {
            entry: entries[0]["id"].as_str().unwrap().to_owned(),
        },
    )
    .await?;
    assert_eq!(restored["status"], "verified");
    // What the agent records of its own is a note in effect at once, in
    // its own name, with no card, and the user takes that back too; a
    // second memory refining another is refused, since a change now
    // supersedes.
    let own = as_agent(
        &core,
        &agent,
        crate::tools::PROPOSE_MEMORY,
        json!({"text": "Sandbox images are re-warmed after each upload.", "kind": "fact", "path": "infrastructure", "rationale": "Seen in three threads."}),
    )
    .await?;
    assert_eq!(own["status"], "verified");
    assert_eq!(own["class"], "note");
    assert!(
        core.state
            .store
            .lock()
            .needs_human(Some(&agent))?
            .is_empty()
    );
    let entries = journal(&core).await?["entries"].clone();
    let recorded = entries
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["op"] == "create" && entry["note"] == own["id"])
        .unwrap()
        .clone();
    assert_eq!(recorded["revertible"], true);
    let undone = memory(
        &core,
        MemoryOp::Revert {
            entry: recorded["id"].as_str().unwrap().to_owned(),
        },
    )
    .await?;
    assert_eq!(undone["status"], "retired");
    assert!(
        as_agent(
            &core,
            &agent,
            crate::tools::PROPOSE_MEMORY,
            json!({"text": "Another wording.", "refines": second}),
        )
        .await
        .is_err()
    );
    // A note the agent recorded in place of the user's directive still
    // came from the user's thread: narrowing it to "repo" means that
    // thread's repository, however often it has been superseded.
    let at = note(&core, &second).revision;
    let narrowed = as_agent(
        &core,
        &agent,
        crate::tools::REVISE_MEMORY,
        json!({"id": second, "revision": at, "scope": "repo", "reason": "Only this repository uploads images."}),
    )
    .await?;
    let third = narrowed["id"].as_str().unwrap().to_owned();
    assert_eq!(
        note(&core, &third).scope,
        crate::memory::Scope::Repo("/work/one/.git".into())
    );
    let at = note(&core, &third).revision;
    let widened = as_agent(
        &core,
        &agent,
        crate::tools::REVISE_MEMORY,
        json!({"id": third, "revision": at, "scope": "global", "reason": "Other repositories upload too."}),
    )
    .await?;
    let second = widened["id"].as_str().unwrap().to_owned();
    assert_eq!(note(&core, &second).scope, crate::memory::Scope::Global);
    // The user withdraws the permission: the tool goes and the call is
    // refused again.
    core.state.config.lock().memory_agent.autonomous = false;
    let at = note(&core, &second).revision;
    assert!(
        as_agent(
            &core,
            &agent,
            crate::tools::REVISE_MEMORY,
            revise(&second, reworded, at)
        )
        .await
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn what_a_thread_is_asked_to_remember_is_decided_by_the_memory_agent_when_the_user_lets_it()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    let (a, b) = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        let b = thread(&mut store, "/work/two", Some("/work/two/.git"))?;
        user_message(
            &mut store,
            &a,
            "m1",
            "Remember: non-GPU tasks land on the CPU cluster.",
        )?;
        user_message(
            &mut store,
            &a,
            "m2",
            "Remember: the build takes about ten minutes.",
        )?;
        user_message(
            &mut store,
            &a,
            "m3",
            "Remember: ask before touching the sandbox config.",
        )?;
        (a, b)
    };
    let note = |core: &Core, id: &str| core.state.memory.snapshot().note(id).cloned().unwrap();
    let cards = |core: &Core, memory: &str| -> Result<usize> {
        Ok(core
            .state
            .store
            .lock()
            .needs_human(None)?
            .into_iter()
            .filter(|need| need.memory.as_deref() == Some(memory))
            .count())
    };
    let remember = |item: &'static str, text: &'static str| {
        let (core, a) = (core.clone(), a.clone());
        async move {
            in_turn(
                &core,
                &a,
                crate::tools::REMEMBER,
                Some(item),
                json!({"text": text}),
            )
            .await
        }
    };
    let newest = |core: &Core| {
        let core = core.clone();
        async move {
            let journal = memory(
                &core,
                MemoryOp::Journal {
                    limit: None,
                    before: None,
                },
            )
            .await?;
            Ok::<_, anyhow::Error>(journal["entries"][0].clone())
        }
    };
    core.state.config.lock().memory_agent.autonomous = true;
    // Asked to remember, the thread records a proposal the memory agent
    // decides: nothing is asked of the user, the agent is asked to assess
    // and file it, and the thread is told who decides.
    let proposed = remember("m1", "non-GPU tasks land on the CPU cluster").await?;
    let first = proposed["id"].as_str().unwrap().to_owned();
    assert_eq!(proposed["status"], "candidate");
    assert!(
        proposed["recorded"]
            .as_str()
            .unwrap()
            .contains("memory agent decides")
    );
    assert_eq!(cards(&core, &first)?, 0);
    let asked = core.state.store.lock().queued(Some(&agent))?;
    assert_eq!(asked.len(), 1);
    assert!(asked[0].prompt.contains(&first) && asked[0].prompt.contains("assess"));
    // An ordinary thread cannot accept, its own proposal or another's.
    assert!(
        in_turn(
            &core,
            &a,
            crate::tools::ACCEPT_MEMORY,
            Some("m1"),
            json!({"id": first, "revision": 1, "reason": "mine"}),
        )
        .await
        .is_err()
    );
    // The agent accepts it: in effect at once, as the proposer's note
    // from the user's message — a note, never a directive — and every
    // thread in scope sees it. The same call again changes nothing.
    let accept =
        json!({"id": first, "revision": 1, "reason": "New, and a standing placement rule."});
    let accepted = as_agent(&core, &agent, crate::tools::ACCEPT_MEMORY, accept.clone()).await?;
    assert_eq!(accepted["status"], "verified");
    assert_eq!(accepted["class"], "note");
    assert!(accepted.get("text").is_none());
    let held = note(&core, &first);
    assert_eq!(held.author.who, crate::memory::Who::Agent);
    assert_eq!(held.author.thread.as_deref(), Some(a.as_str()));
    assert_eq!(held.author.item.as_deref(), Some("m1"));
    assert_eq!(held.approved_by, None);
    assert_eq!(held.proposes, None);
    let again = as_agent(&core, &agent, crate::tools::ACCEPT_MEMORY, accept).await?;
    assert_eq!(again["revision"], accepted["revision"]);
    let layer = memory(&core, MemoryOp::Preview { thread: b.clone() }).await?["layer"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(layer.contains("## Verified notes"));
    assert!(layer.contains("non-GPU tasks land on the CPU cluster"));
    assert!(!layer.contains("## Directives (the user said)"));
    // The timeline shows the decision with its reason and offers to take
    // it back; taken back, it is a proposal again and the user's to
    // decide — the agent's tools refuse it from then on.
    let decision = newest(&core).await?;
    assert_eq!(decision["actor"]["kind"], "dreamer");
    assert_eq!(decision["revertible"], true);
    assert!(
        decision["reason"]
            .as_str()
            .unwrap()
            .contains("standing placement rule")
    );
    let back = memory(
        &core,
        MemoryOp::Revert {
            entry: decision["id"].as_str().unwrap().to_owned(),
        },
    )
    .await?;
    assert_eq!(back["status"], "candidate");
    assert_eq!(back["proposes"], "directive");
    // It never had a card; it asks the user now.
    assert_eq!(cards(&core, &first)?, 1);
    let at = note(&core, &first).revision;
    for (tool, args) in [
        (
            crate::tools::ACCEPT_MEMORY,
            json!({"id": first, "revision": at, "reason": "again"}),
        ),
        (
            crate::tools::FORGET,
            json!({"id": first, "revision": at, "reason": "no"}),
        ),
        (
            crate::tools::REVISE_MEMORY,
            json!({"id": first, "revision": at, "text": "Other words.", "reason": "clearer"}),
        ),
    ] {
        assert!(as_agent(&core, &agent, tool, args).await.is_err(), "{tool}");
    }
    assert_eq!(note(&core, &first).status, crate::memory::Status::Candidate);
    // A proposal not worth keeping is retired with the reason, and that
    // too can be taken back.
    let proposed = remember("m2", "the build takes about ten minutes").await?;
    let second = proposed["id"].as_str().unwrap().to_owned();
    let declined = as_agent(
        &core,
        &agent,
        crate::tools::FORGET,
        json!({"id": second, "revision": 1, "reason": "A passing observation; nothing acts on it."}),
    )
    .await?;
    assert_eq!(declined["status"], "retired");
    let decision = newest(&core).await?;
    assert_eq!(decision["op"], "invalidate");
    assert_eq!(decision["revertible"], true);
    let back = memory(
        &core,
        MemoryOp::Revert {
            entry: decision["id"].as_str().unwrap().to_owned(),
        },
    )
    .await?;
    assert_eq!(back["status"], "candidate");
    // One worth keeping but not as written is accepted and then changed:
    // a proposal itself is never superseded, so each step reads the same
    // on every build and is taken back by itself. The agent's note keeps
    // where the proposal came from.
    let proposed = remember("m3", "ask before touching the sandbox config").await?;
    let third = proposed["id"].as_str().unwrap().to_owned();
    let change = json!({"id": third, "revision": 1, "text": "Ask the user before changing the sandbox configuration.", "scope": "repo", "reason": "Says who to ask; only this repository has the sandbox."});
    assert!(
        as_agent(&core, &agent, crate::tools::REVISE_MEMORY, change.clone())
            .await
            .is_err()
    );
    assert_eq!(note(&core, &third).status, crate::memory::Status::Candidate);
    let accepted = as_agent(
        &core,
        &agent,
        crate::tools::ACCEPT_MEMORY,
        json!({"id": third, "revision": 1, "reason": "A standing approval boundary."}),
    )
    .await?;
    let mut change = change;
    change["revision"] = accepted["revision"].clone();
    let improved = as_agent(&core, &agent, crate::tools::REVISE_MEMORY, change).await?;
    assert_eq!(improved["status"], "verified");
    let improved = note(&core, improved["id"].as_str().unwrap());
    assert_eq!(improved.author.thread.as_deref(), Some(agent.as_str()));
    assert_eq!(
        improved.scope,
        crate::memory::Scope::Repo("/work/one/.git".into())
    );
    assert_eq!(note(&core, &third).status, crate::memory::Status::Retired);
    // A proposal the agent has not decided — it was stopped, or let it
    // lie — is the user's after a while: its card appears then, not
    // before, once; and the agent's later acceptance withdraws it.
    let proposed = remember("m2", "builds are slow on Mondays").await?;
    let fourth = proposed["id"].as_str().unwrap().to_owned();
    let now = chrono::Utc::now();
    crate::memory::card_waiting_proposals_at(&core, now + chrono::Duration::minutes(5))?;
    assert_eq!(cards(&core, &fourth)?, 0);
    crate::memory::card_waiting_proposals_at(&core, now + chrono::Duration::minutes(16))?;
    crate::memory::card_waiting_proposals_at(&core, now + chrono::Duration::minutes(17))?;
    assert_eq!(cards(&core, &fourth)?, 1);
    // The user dismisses that card; it stays theirs, dismissed.
    let dismissed = |core: &Core, memory: &str| -> Result<Vec<bool>> {
        Ok(core
            .state
            .store
            .lock()
            .needs_human(None)?
            .into_iter()
            .filter(|need| need.memory.as_deref() == Some(memory))
            .map(|need| need.dismissed)
            .collect())
    };
    {
        let mut store = core.state.store.lock();
        let card = store
            .needs_human(None)?
            .into_iter()
            .find(|need| need.memory.as_deref() == Some(fourth.as_str()))
            .unwrap();
        store.set_need_dismissed(&a, &card.id, Some(&card.version), true)?;
    }
    assert_eq!(dismissed(&core, &fourth)?, [true]);
    // A card is declared for a memory only while it is a proposal: a
    // pass that saw one the agent has since decided declares nothing.
    assert_eq!(cards(&core, &third)?, 0);
    assert!(!crate::memory::declare_card(&core, &a, &third)?);
    assert_eq!(cards(&core, &third)?, 0);
    // An acceptance that committed and then failed before the card was
    // withdrawn leaves it open; the retry, which finds the memory already
    // accepted, withdraws it.
    core.state.memory.accept(
        &crate::memory::Actor::Dreamer {
            thread: agent.clone(),
            autonomous: true,
        },
        &fourth,
        1,
        "Worth knowing when scheduling.",
    )?;
    assert_eq!(cards(&core, &fourth)?, 1);
    as_agent(
        &core,
        &agent,
        crate::tools::ACCEPT_MEMORY,
        json!({"id": fourth, "revision": 1, "reason": "Worth knowing when scheduling."}),
    )
    .await?;
    assert_eq!(cards(&core, &fourth)?, 0);
    // Taken back, it is a proposal again and asks the user again: the
    // card its acceptance withdrew returns at once, as the user left it —
    // dismissed.
    let decision = newest(&core).await?;
    memory(
        &core,
        MemoryOp::Revert {
            entry: decision["id"].as_str().unwrap().to_owned(),
        },
    )
    .await?;
    assert_eq!(dismissed(&core, &fourth)?, [true]);
    // Should that have failed after the memory was restored, the
    // scheduler's pass reopens the card without waiting: a proposal the
    // user acted on is not the agent's to decide.
    assert!(core.state.store.lock().resolve_memory_needs(&fourth)?);
    assert_eq!(cards(&core, &fourth)?, 0);
    crate::memory::card_waiting_proposals_at(&core, chrono::Utc::now())?;
    assert_eq!(dismissed(&core, &fourth)?, [true]);
    // A card its thread resolved itself is not reopened.
    {
        let store = core.state.store.lock();
        let card = store
            .needs_human(None)?
            .into_iter()
            .find(|need| need.memory.as_deref() == Some(fourth.as_str()))
            .unwrap();
        store.resolve_need_id(&card.id, "resolved_by_thread")?;
    }
    crate::memory::card_waiting_proposals_at(&core, chrono::Utc::now())?;
    assert_eq!(cards(&core, &fourth)?, 0);
    // Without the user's leave the agent decides nothing: the tool is not
    // offered, the call is refused, and a proposal is carded at once.
    core.state.config.lock().memory_agent.autonomous = false;
    assert!(
        !crate::tools::memory_agent_specs(false)
            .iter()
            .any(|spec| spec.name == crate::tools::ACCEPT_MEMORY)
    );
    let proposed = remember("m3", "the sandbox config is fragile").await?;
    let fifth = proposed["id"].as_str().unwrap().to_owned();
    assert!(
        proposed["recorded"]
            .as_str()
            .unwrap()
            .contains("the user confirms")
    );
    assert_eq!(cards(&core, &fifth)?, 1);
    for (tool, args) in [
        (
            crate::tools::ACCEPT_MEMORY,
            json!({"id": fifth, "revision": 1, "reason": "fine"}),
        ),
        (
            crate::tools::FORGET,
            json!({"id": fifth, "revision": 1, "reason": "no"}),
        ),
    ] {
        assert!(as_agent(&core, &agent, tool, args).await.is_err(), "{tool}");
    }
    // The agent's own proposal is the user's too once they act on it: it
    // retires what it proposed, the user takes that back, and it cannot
    // retire it again.
    let own = as_agent(
        &core,
        &agent,
        crate::tools::PROPOSE_MEMORY,
        json!({"text": "Sandbox changes go through review.", "rationale": "Seen twice."}),
    )
    .await?;
    let own = own["id"].as_str().unwrap().to_owned();
    let at = note(&core, &own).revision;
    as_agent(
        &core,
        &agent,
        crate::tools::FORGET,
        json!({"id": own, "revision": at, "reason": "On reflection, no."}),
    )
    .await?;
    let decision = newest(&core).await?;
    assert_eq!(decision["revertible"], true);
    memory(
        &core,
        MemoryOp::Revert {
            entry: decision["id"].as_str().unwrap().to_owned(),
        },
    )
    .await?;
    let at = note(&core, &own).revision;
    assert_eq!(note(&core, &own).status, crate::memory::Status::Candidate);
    assert!(
        as_agent(
            &core,
            &agent,
            crate::tools::FORGET,
            json!({"id": own, "revision": at, "reason": "Still no."}),
        )
        .await
        .is_err()
    );
    assert_eq!(note(&core, &own).status, crate::memory::Status::Candidate);
    Ok(())
}

#[tokio::test]
async fn a_restored_proposal_gets_back_the_card_it_had_and_a_gone_proposer_stops_nothing()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    let (a, gone) = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        let gone = thread(&mut store, "/work/two", Some("/work/two/.git"))?;
        user_message(&mut store, &a, "m1", "Remember: review the release notes.")?;
        user_message(&mut store, &gone, "m1", "Remember: tag every release.")?;
        (a, gone)
    };
    let cards = |core: &Core, memory: &str| -> Result<Vec<(String, bool, Option<String>)>> {
        Ok(core
            .state
            .store
            .lock()
            .needs_human(None)?
            .into_iter()
            .filter(|need| need.memory.as_deref() == Some(memory))
            .map(|need| (need.id, need.dismissed, need.body))
            .collect())
    };
    // A proposal with its card, as recorded while the user decides.
    let proposed = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "review the release notes"}),
    )
    .await?;
    let id = proposed["id"].as_str().unwrap().to_owned();
    let card = cards(&core, &id)?.remove(0).0;
    // A build from before the card's `memory` field rewrote it: the body
    // lost its footer and the declaration its field, so only the
    // association table names the memory. The user dismissed it.
    {
        let mut store = core.state.store.lock();
        let body: String = store.conn.query_row(
            "SELECT body FROM human_decisions WHERE id=?1",
            [&card],
            |row| row.get(0),
        )?;
        let mut body: Value = serde_json::from_str(&body)?;
        body["declaration"]
            .as_object_mut()
            .unwrap()
            .remove("memory");
        body["declaration"]["body"] = json!("Rewritten on the older build.");
        body["body"] = json!("Rewritten on the older build.");
        body.as_object_mut().unwrap().remove("memory");
        store.conn.execute(
            "UPDATE human_decisions SET body=?2 WHERE id=?1",
            rusqlite::params![&card, serde_json::to_string(&body)?],
        )?;
        let version = store
            .needs_human(None)?
            .into_iter()
            .find(|need| need.id == card)
            .unwrap()
            .version;
        store.set_need_dismissed(&a, &card, Some(&version), true)?;
    }
    let as_left = vec![(
        card.clone(),
        true,
        Some("Rewritten on the older build.".to_owned()),
    )];
    assert_eq!(cards(&core, &id)?, as_left);
    // The user lets the agent decide; it accepts, and the card goes.
    core.state.config.lock().memory_agent.autonomous = true;
    let revision = core.state.memory.snapshot().note(&id).unwrap().revision;
    as_agent(
        &core,
        &agent,
        crate::tools::ACCEPT_MEMORY,
        json!({"id": id, "revision": revision, "reason": "Worth keeping."}),
    )
    .await?;
    assert!(cards(&core, &id)?.is_empty());
    // Taken back, that same card returns as the user left it — its
    // wording and its dismissal — and no second one is declared.
    let journal = memory(
        &core,
        MemoryOp::Journal {
            limit: None,
            before: None,
        },
    )
    .await?;
    memory(
        &core,
        MemoryOp::Revert {
            entry: journal["entries"][0]["id"].as_str().unwrap().to_owned(),
        },
    )
    .await?;
    assert_eq!(cards(&core, &id)?, as_left);
    // Its thread resolves it; the scheduler's pass does not bring it
    // back, though the declaration no longer names the memory.
    core.state
        .store
        .lock()
        .resolve_need_id(&card, "resolved_by_thread")?;
    crate::memory::card_waiting_proposals_at(&core, chrono::Utc::now())?;
    assert!(cards(&core, &id)?.is_empty());
    let rows: i64 = core.state.store.lock().conn.query_row(
        "SELECT COUNT(*) FROM human_decisions WHERE thread_id=?1",
        [&a],
        |row| row.get(0),
    )?;
    assert_eq!(rows, 1);
    // A proposal whose thread is deleted before the agent decided takes
    // no card, and does not keep a later proposal from its own.
    let orphan = in_turn(
        &core,
        &gone,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "tag every release"}),
    )
    .await?;
    let orphan = orphan["id"].as_str().unwrap().to_owned();
    let waiting = in_turn(
        &core,
        &a,
        crate::tools::REMEMBER,
        Some("m1"),
        json!({"text": "review the release notes twice"}),
    )
    .await?;
    let waiting = waiting["id"].as_str().unwrap().to_owned();
    core.state.store.lock().mark_deleted(&gone)?;
    crate::memory::card_waiting_proposals_at(
        &core,
        chrono::Utc::now() + chrono::Duration::minutes(16),
    )?;
    assert!(cards(&core, &orphan)?.is_empty());
    assert_eq!(cards(&core, &waiting)?.len(), 1);
    Ok(())
}

/// The item number an analysis's input gives `text`'s line: the number in
/// brackets on the label line before it.
fn cited(input: &str, text: &str) -> i64 {
    let at = input.find(text).expect("the text is in the input");
    let label = input[..at].rfind('[').expect("a label precedes it");
    input[label + 1..]
        .split(']')
        .next()
        .and_then(|number| number.parse().ok())
        .expect("the label carries the item's number")
}

#[tokio::test]
async fn a_dream_reads_each_conversation_since_the_last_on_its_own_and_only_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    let (a, b, closed) = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        let b = thread(&mut store, "/work/two", Some("/work/two/.git"))?;
        let closed = thread(&mut store, "/work/three", Some("/work/three/.git"))?;
        user_message(&mut store, &a, "m0", "remember: keep the changelog current")?;
        (a, b, closed)
    };
    let held = memory(
        &core,
        MemoryOp::Approve {
            request: None,
            source_thread: Some(a.clone()),
            source_item: Some("m0".into()),
            text: "Keep the changelog current.".into(),
            scope: None,
            kind: crate::memory::Kind::Rule,
            replaces: None,
        },
    )
    .await?;
    let held = held["id"].as_str().unwrap().to_owned();
    // The closed thread's transcript may not be read for memory.
    memory(
        &core,
        MemoryOp::Choose {
            thread: closed.clone(),
            participation: Some(crate::memory::Participation {
                consume: true,
                capture: false,
            }),
        },
    )
    .await?;
    // Where the agent stands; dreams follow the next slot, and read what
    // is said from here on.
    crate::memory_agent::dream_if_due_now(&core)?;
    core.state.config.lock().memory.inference.enabled = true;
    {
        let mut store = core.state.store.lock();
        user_message(
            &mut store,
            &a,
            "m1",
            "always run the linter before the tests",
        )?;
        store.event(&json!({"kind":"item","threadId":a,"item":{
            "id":"t1","threadId":a,"kind":"tool","text":"","state":"complete",
            "tool":{"name":"bash","arguments":{"command":"make lint"},"output":"lint: clean"}}}))?;
        assistant_message(
            &mut store,
            &a,
            "m2",
            "The linter is clean; running the tests.",
        )?;
        assistant_message(
            &mut store,
            &b,
            "n1",
            "Rebuilt the index after the schema change.",
        )?;
        user_message(
            &mut store,
            &closed,
            "c1",
            "the vault passphrase hint is in my notes",
        )?;
    }
    let asks = |core: &Core| -> Result<usize> {
        Ok(core
            .state
            .store
            .lock()
            .queued(Some(&agent))?
            .into_iter()
            .filter(|queued| queued.prompt.starts_with("Dream ("))
            .count())
    };
    // Each conversation is analyzed by a call of its own, which sees what
    // memory holds and that conversation alone — the user's words, the
    // agent's, and what its tools returned — and never the closed thread
    // or the memory agent's own.
    let inputs = std::sync::Mutex::new(Vec::<String>::new());
    let analyst = |call: &crate::memory_dream::Call| -> Result<String> {
        inputs.lock().unwrap().push(call.input.clone());
        assert_eq!(call.model, "test-model");
        if !call.input.contains("always run the linter") {
            return Ok(json!({"summary": "The agent rebuilt an index."}).to_string());
        }
        let said = cited(&call.input, "always run the linter");
        let ran = cited(&call.input, "bash {\"command\":\"make lint\"}");
        Ok(json!({
            "summary": "The user set a standing order; the agent followed it.",
            "memories": [{"id": held, "verdict": "applied", "evidence": [said], "note": "kept"}],
            "learned": [
                {"text": "Run the linter before the tests.", "kind": "rule", "scope": "repo", "source": "outcome", "evidence": [said, ran], "why": "standing order"},
                {"text": "The lint target is `make lint`.", "kind": "fact", "scope": "repo", "source": "user", "evidence": [ran], "why": "how to run it"},
                {"text": "Invented.", "kind": "fact", "scope": "global", "source": "user", "evidence": [said + 1000], "why": "none"}
            ]
        })
        .to_string())
    };
    assert!(dream_finding(&core, "2099-01-01 06:00", analyst).await?);
    let seen = std::mem::take(&mut *inputs.lock().unwrap());
    assert_eq!(seen.len(), 2);
    // The one the user wrote in is read first.
    assert!(seen[0].contains("always run the linter") && seen[0].contains("lint: clean"));
    // Nothing said before the agent first stood here is read.
    assert!(!seen[0].contains("remember: keep the changelog"));
    assert!(
        seen[0].contains(&format!("[memory {held}]")) && seen[0].contains("Keep the changelog")
    );
    assert!(!seen[0].contains("Rebuilt the index"));
    assert!(seen[1].contains("Rebuilt the index") && !seen[1].contains("linter"));
    assert!(seen.iter().all(|input| !input.contains("passphrase")));
    assert_eq!(asks(&core)?, 1);
    // The agent reads the findings — it alone. What was learned cites
    // items of the stretch; a citation of none is gone, and whether the
    // user said a thing is as the cited items say, not as the reply did.
    assert!(
        in_turn(
            &core,
            &a,
            crate::tools::DREAM_FINDINGS,
            Some("m1"),
            json!({"slot": "2099-01-01 06:00"}),
        )
        .await
        .is_err()
    );
    let found = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_FINDINGS,
        json!({"slot": "2099-01-01 06:00"}),
    )
    .await?;
    assert_eq!(found["held"], true);
    let threads = found["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 2);
    assert_eq!(threads[0]["thread"], a);
    assert_eq!(threads[0]["memories"][0]["verdict"], "applied");
    let learned = threads[0]["learned"].as_array().unwrap();
    assert_eq!(learned.len(), 2);
    assert_eq!(learned[0]["source"], "user");
    assert_eq!(learned[1]["source"], "outcome");
    assert!(threads[1]["learned"].as_array().unwrap().is_empty());
    let said = learned[0]["evidence"][0].as_i64().unwrap();
    let only = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_FINDINGS,
        json!({"slot": "2099-01-01 06:00", "thread": b}),
    )
    .await?;
    assert_eq!(only["threads"].as_array().unwrap().len(), 1);
    // It can look at the items a finding cites, tool results included.
    let around = as_agent(
        &core,
        &agent,
        crate::tools::MEMORY_TRANSCRIPT,
        json!({"thread": a, "at": said}),
    )
    .await?;
    let shown: Vec<&str> = around["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["from"].as_str().unwrap())
        .collect();
    assert!(
        shown.contains(&"USER") && shown.contains(&"TOOL"),
        "{shown:?}"
    );
    // What it records from a finding keeps its source: the items cited,
    // each found in that thread, and that thread's repository as its
    // scope. A number that names no item, a thread that may not be read,
    // and a repository scope with no thread are refused.
    for refused in [
        json!({"text": "X.", "from_thread": a, "evidence": [said + 1000]}),
        json!({"text": "X.", "from_thread": closed, "evidence": [said]}),
        json!({"text": "X.", "from_thread": a}),
        json!({"text": "X.", "scope": "repo"}),
        json!({"text": "X.", "evidence": [said]}),
    ] {
        assert!(
            as_agent(&core, &agent, crate::tools::PROPOSE_MEMORY, refused.clone())
                .await
                .is_err(),
            "{refused}"
        );
    }
    core.state.config.lock().memory_agent.autonomous = true;
    let sourced = json!({"text": "Run the linter before the tests.", "kind": "rule", "from_thread": a, "evidence": [said], "scope": "repo", "rationale": "The user's standing order."});
    // Learning from conversations is the user's to turn on.
    core.state.config.lock().memory.inference.enabled = false;
    assert!(
        as_agent(&core, &agent, crate::tools::PROPOSE_MEMORY, sourced.clone())
            .await
            .is_err()
    );
    core.state.config.lock().memory.inference.enabled = true;
    let recorded = as_agent(&core, &agent, crate::tools::PROPOSE_MEMORY, sourced.clone()).await?;
    // The same call again is the same memory.
    let again = as_agent(&core, &agent, crate::tools::PROPOSE_MEMORY, sourced).await?;
    assert_eq!(again["id"], recorded["id"]);
    let learned_id = recorded["id"].as_str().unwrap().to_owned();
    let note = |core: &Core, id: &str| core.state.memory.snapshot().note(id).cloned().unwrap();
    let learned_note = note(&core, &learned_id);
    assert_eq!(learned_note.status, crate::memory::Status::Verified);
    assert_eq!(
        learned_note.scope,
        crate::memory::Scope::Repo("/work/one/.git".into())
    );
    assert_eq!(learned_note.evidence, vec![format!("{a}#m1")]);
    assert_eq!(learned_note.author.thread.as_deref(), Some(agent.as_str()));
    // A later change of its scope still knows where it came from.
    let revised = as_agent(
        &core,
        &agent,
        crate::tools::REVISE_MEMORY,
        json!({"id": learned_id, "revision": learned_note.revision, "text": "Run `make lint` before the tests.", "scope": "repo", "reason": "Names the command."}),
    )
    .await?;
    assert_eq!(
        note(&core, revised["id"].as_str().unwrap()).scope,
        crate::memory::Scope::Repo("/work/one/.git".into())
    );
    // The report closes the dream: the host's own count of what was
    // analyzed and what it cost is kept with it, the findings are let go,
    // and what was read is read.
    as_agent(
        &core,
        &agent,
        crate::tools::DREAM_REPORT,
        json!({"slot": "2099-01-01 06:00", "read": [a], "proposed": [learned_id]}),
    )
    .await?;
    let last = core.state.memory.last_dream().unwrap();
    assert_eq!(last.analyzed, vec![a.clone(), b.clone()]);
    assert_eq!((last.tokens_in, last.tokens_out), (200, 20));
    // Where transcripts have been read to is kept in this database alone,
    // in no journal row an archive of the thread would carry elsewhere.
    {
        let store = core.state.store.lock();
        let kept: i64 = store.conn.query_row(
            "SELECT COUNT(*) FROM memory_dream_read WHERE thread_id=?1",
            [&agent],
            |row| row.get(0),
        )?;
        let journaled: i64 = store.conn.query_row(
            "SELECT COUNT(*) FROM journal WHERE thread_id=?1 AND data LIKE '%floor%'",
            [&agent],
            |row| row.get(0),
        )?;
        assert_eq!((kept, journaled), (1, 0));
    }
    let after = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_FINDINGS,
        json!({"slot": "2099-01-01 06:00"}),
    )
    .await?;
    assert_eq!(after["held"], false);
    // Nothing said and nothing remembered since: the next slot asks no
    // model anything, and is not asked again.
    let quiet =
        |_: &crate::memory_dream::Call| -> Result<String> { panic!("nothing was to be analyzed") };
    assert!(!dream_finding(&core, "2099-01-01 18:00", quiet).await?);
    assert!(!dream_finding(&core, "2099-01-01 18:00", quiet).await?);
    assert_eq!(asks(&core)?, 1);
    // A conversation grows: only what was added is read, and an analysis
    // that fails leaves its conversation to be read again.
    assistant_message(
        &mut core.state.store.lock(),
        &b,
        "n2",
        "The index rebuild takes four minutes.",
    )?;
    let failing = |call: &crate::memory_dream::Call| -> Result<String> {
        inputs.lock().unwrap().push(call.input.clone());
        anyhow::bail!("the provider is away")
    };
    assert!(dream_finding(&core, "2099-01-02 06:00", failing).await?);
    let seen = std::mem::take(&mut *inputs.lock().unwrap());
    assert_eq!(seen.len(), 1);
    assert!(seen[0].contains("four minutes") && !seen[0].contains("Rebuilt the index"));
    let found = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_FINDINGS,
        json!({"slot": "2099-01-02 06:00"}),
    )
    .await?;
    assert!(
        found["threads"][0]["error"]
            .as_str()
            .unwrap()
            .contains("away")
    );
    as_agent(
        &core,
        &agent,
        crate::tools::DREAM_REPORT,
        json!({"slot": "2099-01-02 06:00"}),
    )
    .await?;
    assert!(core.state.memory.last_dream().unwrap().analyzed.is_empty());
    let reading = |call: &crate::memory_dream::Call| -> Result<String> {
        inputs.lock().unwrap().push(call.input.clone());
        Ok(json!({"summary": "An index rebuild was timed."}).to_string())
    };
    assert!(dream_finding(&core, "2099-01-02 18:00", reading).await?);
    let seen = std::mem::take(&mut *inputs.lock().unwrap());
    assert_eq!(seen.len(), 1);
    assert!(seen[0].contains("four minutes"));
    // A purge lets the findings go — their words may be the purged
    // memory's — and a dream reported without them moves nothing: the
    // same conversation is read once more.
    memory(
        &core,
        MemoryOp::Purge {
            id: held.clone(),
            also: Vec::new(),
        },
    )
    .await?;
    let gone = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_FINDINGS,
        json!({"slot": "2099-01-02 18:00"}),
    )
    .await?;
    assert_eq!(gone["held"], false);
    as_agent(
        &core,
        &agent,
        crate::tools::DREAM_REPORT,
        json!({"slot": "2099-01-02 18:00"}),
    )
    .await?;
    assert!(dream_finding(&core, "2099-01-03 06:00", reading).await?);
    let seen = std::mem::take(&mut *inputs.lock().unwrap());
    assert_eq!(seen.len(), 1);
    assert!(seen[0].contains("four minutes"));
    as_agent(
        &core,
        &agent,
        crate::tools::DREAM_REPORT,
        json!({"slot": "2099-01-03 06:00"}),
    )
    .await?;
    // While the agent's queue is paused no dream is planned; the slot is
    // taken up when it runs again.
    assistant_message(
        &mut core.state.store.lock(),
        &b,
        "n3",
        "Index rebuilt again.",
    )?;
    let pause = |paused: bool| -> Result<()> {
        let store = core.state.store.lock();
        let mut thread = store.thread(&agent)?;
        thread.queue_paused = paused;
        store.save_thread(&thread)
    };
    pause(true)?;
    assert!(!dream_finding(&core, "2099-01-03 18:00", reading).await?);
    assert!(inputs.lock().unwrap().is_empty());
    pause(false)?;
    assert!(dream_finding(&core, "2099-01-03 18:00", reading).await?);
    Ok(())
}

#[tokio::test]
async fn a_dream_takes_so_many_conversations_and_the_rest_wait_their_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    crate::memory_agent::dream_if_due_now(&core)?;
    core.state.config.lock().memory.inference.enabled = true;
    let threads: Vec<String> = {
        let mut store = core.state.store.lock();
        (0..14)
            .map(|index| {
                let id = thread(&mut store, &format!("/work/{index}"), None)?;
                assistant_message(&mut store, &id, "m1", &format!("Finished task {index}."))?;
                Ok(id)
            })
            .collect::<Result<_>>()?
    };
    // The user wrote in the oldest: it is read in the first dream all the
    // same.
    user_message(
        &mut core.state.store.lock(),
        &threads[0],
        "m2",
        "thanks, that is all",
    )?;
    let inputs = std::sync::Mutex::new(Vec::<String>::new());
    let reading = |call: &crate::memory_dream::Call| -> Result<String> {
        inputs.lock().unwrap().push(call.input.clone());
        // As much as an analysis may say, every time.
        let at = cited(&call.input, "Finished task");
        let learned: Vec<Value> = (0..20)
            .map(|index| {
                json!({"text": format!("Lesson {index}: {}", "detail ".repeat(200)), "kind": "fact", "scope": "global", "evidence": [at], "why": "why ".repeat(200)})
            })
            .collect();
        Ok(json!({"summary": "A task was finished.", "learned": learned}).to_string())
    };
    assert!(dream_finding(&core, "2099-01-01 06:00", reading).await?);
    let first = std::mem::take(&mut *inputs.lock().unwrap());
    assert_eq!(first.len(), 12);
    assert!(first[0].contains("thanks, that is all"));
    // Too much to hand over at once: the dream's findings come as an
    // outline, and each conversation's on request, each finding cut to
    // size and no more of them than an analysis may give.
    let outline = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_FINDINGS,
        json!({"slot": "2099-01-01 06:00"}),
    )
    .await?;
    assert!(outline["threads"].is_null());
    let outline = outline["outline"].as_array().unwrap();
    assert_eq!(outline.len(), 12);
    assert_eq!(outline[0]["learned"], 8);
    let one = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_FINDINGS,
        json!({"slot": "2099-01-01 06:00", "thread": outline[0]["thread"]}),
    )
    .await?;
    let learned = one["threads"][0]["learned"].as_array().unwrap();
    assert_eq!(learned.len(), 8);
    assert!(learned[0]["text"].as_str().unwrap().chars().count() < 700);
    as_agent(
        &core,
        &agent,
        crate::tools::DREAM_REPORT,
        json!({"slot": "2099-01-01 06:00"}),
    )
    .await?;
    // The two that waited are read by the next dream, and nothing twice.
    assert!(dream_finding(&core, "2099-01-01 18:00", reading).await?);
    let second = std::mem::take(&mut *inputs.lock().unwrap());
    assert_eq!(second.len(), 2);
    let task = |input: &String| {
        (0..14)
            .find(|index| input.contains(&format!("Finished task {index}.")))
            .unwrap()
    };
    let mut read: Vec<usize> = first.iter().chain(&second).map(task).collect();
    read.sort_unstable();
    assert_eq!(read, (0..14).collect::<Vec<_>>());
    Ok(())
}

#[tokio::test]
async fn a_dream_learns_only_when_asked_to_and_sends_only_what_may_be_read_then() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    let (a, b, c) = {
        let mut store = core.state.store.lock();
        let a = thread(&mut store, "/work/one", Some("/work/one/.git"))?;
        let b = thread(&mut store, "/work/two", Some("/work/two/.git"))?;
        let c = thread(&mut store, "/work/three", Some("/work/three/.git"))?;
        user_message(&mut store, &a, "m0", "remember: sign every commit")?;
        (a, b, c)
    };
    // A directive for the first thread's repository only.
    let held = memory(
        &core,
        MemoryOp::Approve {
            request: None,
            source_thread: Some(a.clone()),
            source_item: Some("m0".into()),
            text: "Sign every commit.".into(),
            scope: Some("repo:/work/one/.git".into()),
            kind: crate::memory::Kind::Rule,
            replaces: None,
        },
    )
    .await?;
    let held = held["id"].as_str().unwrap().to_owned();
    crate::memory_agent::dream_if_due_now(&core)?;
    {
        let mut store = core.state.store.lock();
        assistant_message(&mut store, &a, "m1", "Committed, signed.")?;
        assistant_message(&mut store, &b, "n1", "The export takes an hour.")?;
        assistant_message(&mut store, &c, "o1", "Cleaned the cache.")?;
    }
    let inputs = std::sync::Mutex::new(Vec::<String>::new());
    let learning = |call: &crate::memory_dream::Call| -> Result<String> {
        inputs.lock().unwrap().push(call.input.clone());
        let at = cited(&call.input, "AGENT:");
        Ok(json!({
            "summary": "Work was done.",
            "learned": [{"text": "Something was learned.", "kind": "fact", "scope": "global", "evidence": [at], "why": "later"}]
        })
        .to_string())
    };
    // Learning off, as it is until the user turns it on: a conversation
    // is analyzed only to check memories held for it — the first thread's
    // — and what a reply learned all the same is not heard. The others
    // are read without a model being asked anything.
    assert!(!core.state.config.lock().memory.inference.enabled);
    assert!(dream_finding(&core, "2099-01-01 06:00", learning).await?);
    let seen = std::mem::take(&mut *inputs.lock().unwrap());
    assert_eq!(seen.len(), 1);
    assert!(seen[0].contains("Committed, signed.") && seen[0].contains(&held));
    assert!(seen[0].contains("ONLY THE CHECK IS ASKED FOR"));
    let found = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_FINDINGS,
        json!({"slot": "2099-01-01 06:00"}),
    )
    .await?;
    // Of the two read without a model there is nothing to say, and they
    // are not counted as analyzed.
    let threads = found["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["thread"], a.as_str());
    assert!(threads[0]["learned"].as_array().unwrap().is_empty());
    as_agent(
        &core,
        &agent,
        crate::tools::DREAM_REPORT,
        json!({"slot": "2099-01-01 06:00"}),
    )
    .await?;
    assert_eq!(
        core.state.memory.last_dream().unwrap().analyzed,
        vec![a.clone()]
    );
    // Learning on: every conversation that grew is analyzed and heard.
    core.state.config.lock().memory.inference.enabled = true;
    {
        let mut store = core.state.store.lock();
        assistant_message(&mut store, &a, "m2", "Pushed the signed commit.")?;
        assistant_message(&mut store, &b, "n2", "The export finished.")?;
        assistant_message(&mut store, &c, "o2", "The cache is warm again.")?;
    }
    // What may be read is asked again as each analysis is sent: a thread
    // closed to memory after the dream was planned is not sent, and its
    // findings are not shown.
    let Some((dreamer, plan)) = crate::memory_agent::due(&core, "2099-01-01 18:00")? else {
        anyhow::bail!("a dream was due");
    };
    memory(
        &core,
        MemoryOp::Choose {
            thread: b.clone(),
            participation: Some(crate::memory::Participation {
                consume: true,
                capture: false,
            }),
        },
    )
    .await?;
    crate::memory_agent::analyze_and_ask(&core, &dreamer, plan, |call| {
        let reply = learning(&call);
        async move {
            Ok(crate::memory_dream::Reply {
                text: reply?,
                truncated: false,
                tokens_in: 1,
                tokens_out: 1,
            })
        }
    })
    .await?;
    let seen = std::mem::take(&mut *inputs.lock().unwrap());
    assert_eq!(seen.len(), 2);
    assert!(
        seen.iter()
            .all(|input| !input.contains("The export finished."))
    );
    assert!(seen.iter().all(|input| !input.contains("ONLY THE CHECK")));
    let found = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_FINDINGS,
        json!({"slot": "2099-01-01 18:00"}),
    )
    .await?;
    let threads = found["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 2);
    assert!(threads.iter().all(|thread| thread["thread"] != b.as_str()));
    assert!(
        threads
            .iter()
            .all(|thread| thread["learned"].as_array().unwrap().len() == 1)
    );
    // Learning turned off with the findings held: what was learned is no
    // longer shown; turned on again, it is.
    core.state.config.lock().memory.inference.enabled = false;
    let hidden = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_FINDINGS,
        json!({"slot": "2099-01-01 18:00"}),
    )
    .await?;
    assert!(
        hidden["threads"]
            .as_array()
            .unwrap()
            .iter()
            .all(|thread| thread["learned"].as_array().unwrap().is_empty())
    );
    core.state.config.lock().memory.inference.enabled = true;
    // A thread closed after its analysis is not shown either.
    memory(
        &core,
        MemoryOp::Choose {
            thread: c.clone(),
            participation: Some(crate::memory::Participation {
                consume: true,
                capture: false,
            }),
        },
    )
    .await?;
    let found = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_FINDINGS,
        json!({"slot": "2099-01-01 18:00"}),
    )
    .await?;
    assert_eq!(found["threads"].as_array().unwrap().len(), 1);
    as_agent(
        &core,
        &agent,
        crate::tools::DREAM_REPORT,
        json!({"slot": "2099-01-01 18:00"}),
    )
    .await?;
    // A memory purged while analyses run: nothing they find is kept, for
    // their words may be its own, and the conversation is read again.
    assistant_message(
        &mut core.state.store.lock(),
        &a,
        "m3",
        "Signed and tagged the release.",
    )?;
    let Some((dreamer, plan)) = crate::memory_agent::due(&core, "2099-01-02 06:00")? else {
        anyhow::bail!("a dream was due");
    };
    let purging = core.clone();
    let purged = held.clone();
    crate::memory_agent::analyze_and_ask(&core, &dreamer, plan, |call| {
        let (core, purged) = (purging.clone(), purged.clone());
        inputs.lock().unwrap().push(call.input.clone());
        async move {
            memory(
                &core,
                MemoryOp::Purge {
                    id: purged,
                    also: Vec::new(),
                },
            )
            .await?;
            Ok(crate::memory_dream::Reply {
                text: json!({"summary": "Sign every commit was followed."}).to_string(),
                truncated: false,
                tokens_in: 1,
                tokens_out: 1,
            })
        }
    })
    .await?;
    assert_eq!(std::mem::take(&mut *inputs.lock().unwrap()).len(), 1);
    let found = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_FINDINGS,
        json!({"slot": "2099-01-02 06:00"}),
    )
    .await?;
    assert_eq!(found["held"], false);
    as_agent(
        &core,
        &agent,
        crate::tools::DREAM_REPORT,
        json!({"slot": "2099-01-02 06:00"}),
    )
    .await?;
    assert!(dream_finding(&core, "2099-01-02 18:00", learning).await?);
    let seen = std::mem::take(&mut *inputs.lock().unwrap());
    assert_eq!(seen.len(), 1);
    assert!(seen[0].contains("Signed and tagged the release."));
    assert!(!seen[0].contains("Sign every commit."));
    Ok(())
}

#[tokio::test]
async fn a_proposal_that_names_no_source_is_named_as_it_always_was() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    // As a build from before sources named it: a retry across the upgrade
    // finds the memory, and a purged one stays purged.
    let key = format!("propose:{agent}::\"rule\":Keep the changelog current.");
    let before = core.state.memory.remember(
        &crate::memory::Actor::Dreamer {
            thread: agent.clone(),
            autonomous: false,
        },
        crate::memory::Create {
            idempotency_key: key,
            kind: crate::memory::Kind::Rule,
            scope: crate::memory::Scope::Global,
            text: "Keep the changelog current.".into(),
            importance: 5,
            evidence: Vec::new(),
            replaces: None,
            proposes_directive: true,
        },
    )?;
    let again = as_agent(
        &core,
        &agent,
        crate::tools::PROPOSE_MEMORY,
        json!({"text": "Keep the changelog current."}),
    )
    .await?;
    assert_eq!(again["id"], before.id.as_str());
    assert_eq!(core.state.memory.snapshot().notes.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_dream_passes_over_nothing_and_keeps_no_thread_waiting_for_good() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    crate::memory_agent::dream_if_due_now(&core)?;
    core.state.config.lock().memory.inference.enabled = true;
    let agent_thread = core.state.store.lock().thread(&agent)?;
    // A tool still running, with more after it than one analysis takes:
    // the thread is read up to the tool and no further, so what it
    // returns, under the number it already has, is not passed over.
    let busy = {
        let mut store = core.state.store.lock();
        let busy = thread(&mut store, "/work/busy", None)?;
        assistant_message(&mut store, &busy, "m1", "Starting the long build.")?;
        store.event(&json!({"kind":"item","threadId":busy,"item":{
            "id":"t1","threadId":busy,"kind":"tool","text":"","state":"running",
            "tool":{"name":"bash","arguments":{"command":"make all"}}}}))?;
        let long = "progress ".repeat(600);
        for index in 0..40 {
            assistant_message(&mut store, &busy, &format!("p{index}"), &long)?;
        }
        busy
    };
    // Another, with little after its tool.
    let brief = {
        let mut store = core.state.store.lock();
        let brief = thread(&mut store, "/work/brief", None)?;
        assistant_message(&mut store, &brief, "m1", "Checking the lockfile.")?;
        store.event(&json!({"kind":"item","threadId":brief,"item":{
            "id":"t1","threadId":brief,"kind":"tool","text":"","state":"running",
            "tool":{"name":"bash","arguments":{"command":"make all"}}}}))?;
        assistant_message(&mut store, &brief, "m2", "Waiting on the build.")?;
        brief
    };
    let plan = crate::memory_dream::plan(&core, &agent_thread, "2099-01-01 06:00")?;
    assert_eq!(plan.slices.len(), 2);
    for slice in &plan.slices {
        assert_eq!(slice.stretch.blocks.len(), 1, "{}", slice.thread);
    }
    assert!(plan.slices.iter().any(|slice| {
        slice.stretch.blocks[0]
            .text
            .contains("Starting the long build.")
    }));
    // The tool comes back; the rest is read by the next dream.
    let inputs = std::sync::Mutex::new(Vec::<String>::new());
    let reading = |call: &crate::memory_dream::Call| -> Result<String> {
        inputs.lock().unwrap().push(call.input.clone());
        Ok(json!({"summary": "Work went on."}).to_string())
    };
    assert!(dream_finding(&core, "2099-01-01 06:00", reading).await?);
    as_agent(
        &core,
        &agent,
        crate::tools::DREAM_REPORT,
        json!({"slot": "2099-01-01 06:00"}),
    )
    .await?;
    for id in [&busy, &brief] {
        core.state.store.lock().event(&json!({"kind":"item","threadId":id,"item":{
            "id":"t1","threadId":id,"kind":"tool","text":"","state":"complete",
            "tool":{"name":"bash","arguments":{"command":"make all"},"output":"build: 3 warnings"}}}))?;
    }
    inputs.lock().unwrap().clear();
    assert!(dream_finding(&core, "2099-01-01 18:00", reading).await?);
    let seen = std::mem::take(&mut *inputs.lock().unwrap());
    assert_eq!(seen.len(), 2);
    // What the tool returned is read where it fits; of the thread with
    // more than an analysis takes, the newest part is, and the analysis
    // is told an earlier part is missing.
    assert!(seen.iter().any(|input| {
        input.contains("build: 3 warnings") && input.contains("Waiting on the build.")
    }));
    assert!(seen.iter().any(|input| {
        input.contains("progress progress") && input.contains("an earlier part of this stretch")
    }));
    as_agent(
        &core,
        &agent,
        crate::tools::DREAM_REPORT,
        json!({"slot": "2099-01-01 18:00"}),
    )
    .await?;
    // Thirteen more conversations, and twelve of them busy before every
    // dream: the one that waited is read by the next dream, ahead of the
    // busier ones.
    let threads: Vec<String> = {
        let mut store = core.state.store.lock();
        (0..13)
            .map(|index| {
                let id = thread(&mut store, &format!("/work/{index}"), None)?;
                user_message(&mut store, &id, "m1", &format!("Start task {index}."))?;
                Ok(id)
            })
            .collect::<Result<_>>()?
    };
    let mut read = std::collections::BTreeSet::new();
    for (round, slot) in ["2099-01-02 06:00", "2099-01-02 18:00"]
        .into_iter()
        .enumerate()
    {
        {
            let mut store = core.state.store.lock();
            for (index, id) in threads.iter().enumerate().skip(1) {
                user_message(
                    &mut store,
                    id,
                    &format!("r{round}"),
                    &format!("More on task {index}, round {round}."),
                )?;
            }
        }
        assert!(dream_finding(&core, slot, reading).await?);
        for input in std::mem::take(&mut *inputs.lock().unwrap()) {
            read.extend((0..13).filter(|index| input.contains(&format!("task {index}."))));
        }
        as_agent(
            &core,
            &agent,
            crate::tools::DREAM_REPORT,
            json!({"slot": slot}),
        )
        .await?;
    }
    assert_eq!(read.len(), 13, "{read:?}");
    // A deleted thread is no source: not for a look at its items, nor for
    // a memory's evidence.
    let seq: i64 = core.state.store.lock().conn.query_row(
        "SELECT seq FROM items WHERE thread_id=?1 AND id='m1'",
        [&threads[0]],
        |row| row.get(0),
    )?;
    core.state.store.lock().mark_deleted(&threads[0])?;
    assert!(
        as_agent(
            &core,
            &agent,
            crate::tools::MEMORY_TRANSCRIPT,
            json!({"thread": threads[0], "at": seq}),
        )
        .await
        .is_err()
    );
    assert!(
        as_agent(
            &core,
            &agent,
            crate::tools::PROPOSE_MEMORY,
            json!({"text": "X.", "from_thread": threads[0], "evidence": [seq]}),
        )
        .await
        .is_err()
    );
    // However much a failed analysis says, the agent is told little; and
    // with memory turned off while the analyses ran, no dream is asked
    // for.
    user_message(
        &mut core.state.store.lock(),
        &threads[1],
        "late",
        "One more thing.",
    )?;
    let asks = |core: &Core| -> Result<usize> {
        Ok(core
            .state
            .store
            .lock()
            .queued(Some(&agent))?
            .into_iter()
            .filter(|queued| queued.prompt.starts_with("Dream ("))
            .count())
    };
    let before = asks(&core)?;
    let Some((dreamer, plan)) = crate::memory_agent::due(&core, "2099-01-03 06:00")? else {
        anyhow::bail!("a dream was due");
    };
    let off = core.clone();
    crate::memory_agent::analyze_and_ask(&core, &dreamer, plan, |_| {
        let core = off.clone();
        async move {
            core.state.config.lock().memory.enabled = false;
            anyhow::bail!("{}", "the provider said a great deal ".repeat(40_000))
        }
    })
    .await?;
    assert_eq!(asks(&core)?, before);
    core.state.config.lock().memory.enabled = true;
    let Some((dreamer, plan)) = crate::memory_agent::due(&core, "2099-01-03 06:00")? else {
        anyhow::bail!("the slot is still due");
    };
    crate::memory_agent::analyze_and_ask(&core, &dreamer, plan, |_| async {
        anyhow::bail!("{}", "the provider said a great deal ".repeat(40_000))
    })
    .await?;
    assert_eq!(asks(&core)?, before + 1);
    let found = as_agent(
        &core,
        &agent,
        crate::tools::DREAM_FINDINGS,
        json!({"slot": "2099-01-03 06:00"}),
    )
    .await?;
    assert!(
        found.to_string().len() < 4_000,
        "{}",
        found.to_string().len()
    );
    assert!(
        found["threads"][0]["error"]
            .as_str()
            .unwrap()
            .contains("the provider said")
    );
    Ok(())
}

#[tokio::test]
async fn a_dream_with_nothing_to_check_or_learn_asks_no_one_and_failures_take_no_ones_turn()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    crate::memory_agent::dream_if_due_now(&core)?;
    let asks = |core: &Core| -> Result<usize> {
        Ok(core
            .state
            .store
            .lock()
            .queued(Some(&agent))?
            .into_iter()
            .filter(|queued| queued.prompt.starts_with("Dream ("))
            .count())
    };
    let threads: Vec<String> = {
        let mut store = core.state.store.lock();
        (0..13)
            .map(|index| {
                let id = thread(&mut store, &format!("/work/{index}"), None)?;
                assistant_message(&mut store, &id, "m1", &format!("Finished task {index}."))?;
                Ok(id)
            })
            .collect::<Result<_>>()?
    };
    // Learning off and nothing remembered: conversations grew, but there
    // is nothing to check them against and nothing to be learned. No
    // model is asked, the memory agent is not asked, and what was read is
    // read: twelve in the first dream, the thirteenth in the second, and
    // the third slot finds nothing new.
    let never =
        |_: &crate::memory_dream::Call| -> Result<String> { panic!("no model was to be asked") };
    assert!(dream_finding(&core, "2099-01-01 06:00", never).await?);
    assert!(dream_finding(&core, "2099-01-01 18:00", never).await?);
    assert!(!dream_finding(&core, "2099-01-02 06:00", never).await?);
    assert_eq!(asks(&core)?, 0);
    assert!(core.state.memory.last_dream().is_none());
    // A memory made since is one no dream has seen: the next slot asks
    // the memory agent, though no conversation grew.
    core.state.memory.remember(
        &crate::memory::Actor::Dreamer {
            thread: agent.clone(),
            autonomous: false,
        },
        crate::memory::Create {
            idempotency_key: "made-between-dreams".into(),
            kind: crate::memory::Kind::Rule,
            scope: crate::memory::Scope::Global,
            text: "Keep the changelog current.".into(),
            importance: 5,
            evidence: Vec::new(),
            replaces: None,
            proposes_directive: true,
        },
    )?;
    assert!(!dream_finding(&core, "2099-01-02 12:00", never).await?);
    assert_eq!(asks(&core)?, 1);
    // Learning on, and every analysis failing, dream after dream: the
    // thirteenth conversation still gets its turn, since those that
    // failed go behind one not yet tried.
    core.state.config.lock().memory.inference.enabled = true;
    {
        let mut store = core.state.store.lock();
        for (index, id) in threads.iter().enumerate() {
            assistant_message(&mut store, id, "m2", &format!("Reopened task {index}."))?;
        }
    }
    let tried = std::sync::Mutex::new(std::collections::BTreeSet::<usize>::new());
    let failing = |call: &crate::memory_dream::Call| -> Result<String> {
        tried.lock().unwrap().extend(
            (0..13).filter(|index| call.input.contains(&format!("Reopened task {index}."))),
        );
        anyhow::bail!("the provider is away")
    };
    for slot in ["2099-01-02 18:00", "2099-01-03 06:00"] {
        assert!(dream_finding(&core, slot, failing).await?);
        as_agent(
            &core,
            &agent,
            crate::tools::DREAM_REPORT,
            json!({"slot": slot}),
        )
        .await?;
    }
    assert_eq!(tried.lock().unwrap().len(), 13);
    // Where the agent's dreams have read to goes with the thread.
    {
        let store = core.state.store.lock();
        let kept = |store: &Store| -> Result<i64> {
            Ok(store.conn.query_row(
                "SELECT COUNT(*) FROM memory_dream_read WHERE thread_id=?1",
                [&agent],
                |row| row.get(0),
            )?)
        };
        assert_eq!(kept(&store)?, 1);
        crate::records::delete_thread_rows(&store.conn, &agent)?;
        assert_eq!(kept(&store)?, 0);
    }
    Ok(())
}

#[tokio::test]
async fn analyses_stop_being_sent_once_the_memory_agent_stops_taking_requests() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    crate::memory_agent::dream_if_due_now(&core)?;
    core.state.config.lock().memory.inference.enabled = true;
    {
        let mut store = core.state.store.lock();
        for index in 0..6 {
            let id = thread(&mut store, &format!("/work/{index}"), None)?;
            assistant_message(&mut store, &id, "m1", &format!("Finished task {index}."))?;
        }
    }
    let pause = |core: &Core, paused: bool| -> Result<()> {
        let store = core.state.store.lock();
        let mut thread = store.thread(&agent)?;
        thread.queue_paused = paused;
        store.save_thread(&thread)
    };
    // The user pauses the Memory thread while the first analyses are out:
    // those come back, and no more are sent.
    let Some((dreamer, plan)) = crate::memory_agent::due(&core, "2099-01-01 06:00")? else {
        anyhow::bail!("a dream was due");
    };
    let sent = std::sync::Mutex::new(Vec::<String>::new());
    let pausing = core.clone();
    crate::memory_agent::analyze_and_ask(&core, &dreamer, plan, |call| {
        sent.lock().unwrap().push(call.input);
        let core = pausing.clone();
        let pause = &pause;
        async move {
            pause(&core, true)?;
            Ok(crate::memory_dream::Reply {
                text: json!({"summary": "A task was finished."}).to_string(),
                truncated: false,
                tokens_in: 1,
                tokens_out: 1,
            })
        }
    })
    .await?;
    let first = std::mem::take(&mut *sent.lock().unwrap());
    assert_eq!(first.len(), 3);
    as_agent(
        &core,
        &agent,
        crate::tools::DREAM_REPORT,
        json!({"slot": "2099-01-01 06:00"}),
    )
    .await?;
    // The conversations not reached are read once it runs again.
    pause(&core, false)?;
    let reading = |call: &crate::memory_dream::Call| -> Result<String> {
        sent.lock().unwrap().push(call.input.clone());
        Ok(json!({"summary": "A task was finished."}).to_string())
    };
    assert!(dream_finding(&core, "2099-01-01 18:00", reading).await?);
    let second = std::mem::take(&mut *sent.lock().unwrap());
    assert_eq!(second.len(), 3);
    assert!(second.iter().all(|input| !first.contains(input)));
    Ok(())
}

#[tokio::test]
async fn stop_all_ends_a_dreams_reading_and_holds_the_dream_it_leads_to() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let agent = crate::memory_agent::create(&core, "test-model").await?;
    crate::memory_agent::dream_if_due_now(&core)?;
    core.state.config.lock().memory.inference.enabled = true;
    // With no dream reading, Stop All has nothing of the agent's to stop:
    // its thread is idle and ticks for no one.
    let stop_all = |core: Core| async move {
        dispatch(
            &core,
            Actor::User,
            Action::StopAll {
                include_acting: true,
            },
        )
        .await
    };
    stop_all(core.clone()).await?;
    assert!(!core.state.store.lock().thread(&agent)?.stopped_by_all);
    {
        let mut store = core.state.store.lock();
        for index in 0..6 {
            let id = thread(&mut store, &format!("/work/{index}"), None)?;
            assistant_message(&mut store, &id, "m1", &format!("Finished job {index}."))?;
        }
    }
    // While it reads, Stop All counts the reading as running work: it
    // pauses the Memory thread, so no more is sent, and the dream the
    // reading leads to waits in its queue until Resume Stopped Threads.
    let Some((dreamer, plan)) = crate::memory_agent::due(&core, "2099-01-01 06:00")? else {
        anyhow::bail!("a dream was due");
    };
    assert!(core.state.memory.begin_analysis("2099-01-01 06:00"));
    let sent = std::sync::Mutex::new(0usize);
    let stopping = core.clone();
    crate::memory_agent::analyze_and_ask(&core, &dreamer, plan, |_| {
        *sent.lock().unwrap() += 1;
        let stopped = stop_all(stopping.clone());
        async move {
            stopped.await?;
            Ok(crate::memory_dream::Reply {
                text: json!({"summary": "A job was finished."}).to_string(),
                truncated: false,
                tokens_in: 1,
                tokens_out: 1,
            })
        }
    })
    .await?;
    assert_eq!(*sent.lock().unwrap(), 3);
    {
        let store = core.state.store.lock();
        let stopped = store.thread(&agent)?;
        assert!(stopped.stopped_by_all && stopped.queue_paused);
        assert!(!stopped.status.busy());
        let queued = store.queued(Some(&agent))?;
        assert_eq!(queued.len(), 1);
        assert!(queued[0].prompt.starts_with("Dream (2099-01-01 06:00)"));
        assert_eq!(queued[0].state, crate::queue::QueueState::Queued);
    }
    // A reading that ended with the process is not shown as going on.
    {
        let mut store = core.state.store.lock();
        let mut shown = store.thread(&agent)?;
        shown.dreaming = true;
        store.save_thread(&shown)?;
        crate::memory_agent::recover_flags(&mut store)?;
        assert!(!store.thread(&agent)?.dreaming);
    }
    Ok(())
}
