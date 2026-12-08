//! Every field the host's types mark as naming a thread
//! (`river_pilot_core::thread_refs`), written to `apps/desktop/src/threadRefs.json`.
//! The window's registry of thread references (`apps/desktop/src/threadRefs.ts`)
//! must list exactly these, which a vitest test checks: the window sends
//! nothing naming a thread its host has not confirmed, and a field missing
//! from the registry would slip past it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use river_pilot_core::{action::Action, sync::TurnsArgs, thread_refs};
use schemars::Schema;
use serde_json::{Value, json};

use crate::compose::{AnswerMessage, Message};

/// Field names that say they hold a thread wherever they appear.
const THREAD_NAMES: [&str; 5] = ["thread", "threadId", "threadIds", "threads", "sourceThread"];

fn file() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../src/threadRefs.json")
}

fn under(prefix: &str, paths: BTreeSet<String>) -> Vec<String> {
    paths
        .into_iter()
        .map(|path| format!("{prefix}.{path}"))
        .collect()
}

/// The host calls whose argument types carry their thread fields, by
/// command: `act` by action, `pull` by call.
fn schemas() -> [(&'static str, Schema); 4] {
    [
        ("act", schemars::schema_for!(Action)),
        ("pull", schemars::schema_for!(TurnsArgs)),
        ("compose_send", schemars::schema_for!(Message)),
        ("compose_answer", schemars::schema_for!(AnswerMessage)),
    ]
}

fn references() -> Value {
    let [act, pull, send, answer] = schemas();
    let actions: BTreeMap<String, Vec<String>> = thread_refs::variant_paths(&act.1, "action")
        .into_iter()
        .map(|(action, paths)| (action, under("action", paths)))
        .collect();
    json!({
        "act": actions,
        "compose_answer": under("answer", thread_refs::paths(&answer.1)),
        "compose_send": under("message", thread_refs::paths(&send.1)),
        "pull": { "turns": under("args", thread_refs::paths(&pull.1)) },
    })
}

#[test]
fn the_window_is_told_every_field_that_names_a_thread() {
    let expected = format!(
        "{}\n",
        serde_json::to_string_pretty(&references()).expect("thread references serialize")
    );
    let path = file();
    if std::env::var_os("RIVER_PILOT_UPDATE_THREAD_REFERENCES").is_some() {
        std::fs::write(&path, &expected).expect("writing threadRefs.json");
        return;
    }
    let written = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert!(
        written == expected,
        "{} is out of date. Run `RIVER_PILOT_UPDATE_THREAD_REFERENCES=1 cargo test -p river-pilot thread_references`, \
         then make apps/desktop/src/threadRefs.ts list the same fields.\nexpected:\n{expected}",
        path.display()
    );
}

#[test]
fn every_field_named_for_a_thread_is_marked_as_one() {
    for (command, schema) in schemas() {
        assert_eq!(
            thread_refs::unmarked(&schema, &THREAD_NAMES),
            BTreeSet::new(),
            "{command}: a field named for a thread is not marked with `thread_refs::mark`"
        );
    }
    // Every action's own `id` is the thread it acts on (`Action::thread_id`).
    let [(_, act), ..] = schemas();
    let marked = thread_refs::variant_paths(&act, "action");
    for variant in act.as_value()["oneOf"]
        .as_array()
        .expect("Action is an enum")
    {
        let action = variant["properties"]["action"]["const"]
            .as_str()
            .expect("each action is tagged");
        if variant["properties"].get("id").is_some() {
            assert!(
                marked.get(action).is_some_and(|paths| paths.contains("id")),
                "{action}: its `id` names a thread but is not marked with `thread_refs::mark`"
            );
        }
    }
}
