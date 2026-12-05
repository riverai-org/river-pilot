use anyhow::Result;
use serde_json::json;
use uuid::Uuid;

use crate::{
    mentions::{mentioned_threads, with_mentioned_context},
    model::Workspace,
    store::Store,
};

fn create(store: &mut Store, title: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        title,
        Workspace {
            cwd: "/tmp/checkout".into(),
            repository: None,
            branch: Some("feature/mentions".into()),
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(id)
}

fn message(store: &mut Store, id: &str, kind: &str, n: u32, text: &str) -> Result<()> {
    store.event(&json!({"threadId":id,"kind":"item","item":{"id":format!("{kind}-{n}"),"threadId":id,"kind":kind,"text":text,"state":"complete"}}))?;
    Ok(())
}

#[test]
fn mention_links_are_parsed_once_each_in_order() {
    let text = "Compare [@Alpha](thread:a-1) with [@Beta](thread:b-2), then [@Alpha](thread:a-1) again; ignore [file](src/main.rs) and (thread:) and [x](thread:bad id).";
    assert_eq!(mentioned_threads(text), vec!["a-1", "b-2"]);
    assert!(mentioned_threads("no links here").is_empty());
}

#[test]
fn mentioned_threads_attach_their_context_after_the_prompt() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let caller = create(&mut store, "Caller")?;
    let other = create(&mut store, "Mentions research")?;
    for n in 0..25 {
        message(&mut store, &other, "user", n, &format!("Ask {n}"))?;
        message(&mut store, &other, "assistant", n, &format!("Reply {n}"))?;
    }
    store.event(&json!({"threadId":other,"kind":"item","item":{"id":"tool-1","threadId":other,"kind":"tool","text":"","state":"complete","tool":{"name":"bash","input":"{}","output":"secret tool output"}}}))?;
    store.save_pr(
        &other,
        json!({"id":"pr-1","url":"https://example.test/pr/1","title":"Add mentions","state":"open"}),
    )?;
    store.record_milestone(
        &other,
        &json!({"title":"Composer completes thread mentions","kind":"feature","state":"completed","evidence":["src/ThreadChat.tsx"],"area":"river-pilot"}),
    )?;
    store
        .patch(json!({"id":other,"draft":"private draft","instructions":"private instructions"}))?;

    let prompt = format!("Continue [@Mentions research](thread:{other}) here.");
    let body = with_mentioned_context(&store, &caller, &prompt)?;
    assert!(body.starts_with(&prompt));
    let context = &body[prompt.len()..];
    assert!(context.contains(&format!(
        "Referenced thread \"Mentions research\" ({other})"
    )));
    assert!(context.contains("Status: idle · Placement: active"));
    assert!(context.contains("Workspace: /tmp/checkout (branch feature/mentions)"));
    assert!(context.contains("- https://example.test/pr/1 (open) Add mentions"));
    assert!(context.contains("- [completed] Composer completes thread mentions"));
    assert!(context.contains("latest 20 of 50 messages"));
    assert!(!context.contains("Ask 14"));
    assert!(context.contains("User: Ask 15"));
    assert!(context.contains("Agent: Reply 24"));
    assert!(!context.contains("secret tool output"));
    assert!(!context.contains("private draft"));
    assert!(!context.contains("private instructions"));
    assert!(context.contains(&format!("read_thread with id={other}")));
    Ok(())
}

#[test]
fn self_mentions_and_unknown_threads_do_not_leak_or_fail() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let caller = create(&mut store, "Caller")?;
    let prompt = format!("See [@Caller](thread:{caller}) and [@Gone](thread:missing-thread).");
    let body = with_mentioned_context(&store, &caller, &prompt)?;
    assert_eq!(body.matches("Referenced thread").count(), 1);
    assert!(body.contains("Referenced thread missing-thread is not available to this thread."));
    assert!(!body.contains(&format!("Referenced thread \"Caller\" ({caller})")));
    Ok(())
}
