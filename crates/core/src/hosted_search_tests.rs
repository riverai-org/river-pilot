use std::collections::HashMap;

use river_pilot_harness::Item;
use serde_json::{Value, json};

use crate::{
    agent::ui_items,
    model::{ItemKind, ItemState},
};

fn shown(items: &[Value]) -> Vec<crate::model::Item> {
    let mut calls = HashMap::new();
    items
        .iter()
        .flat_map(|item| {
            let item: Item = serde_json::from_value(item.clone()).unwrap();
            ui_items("t", &item, &mut calls, false)
        })
        .collect()
}

#[test]
fn an_openai_search_runs_then_completes_with_its_sources() {
    let rows = shown(&[
        json!({"type":"web_search_call","id":"ws_1","status":"in_progress"}),
        json!({"type":"web_search_call","id":"ws_1","status":"completed",
            "action":{"type":"search","query":"latest rust","sources":[
                {"type":"url","url":"https://blog.rust-lang.org/releases/"},
                {"type":"url","url":"https://github.com/rust-lang/rust/releases"}]}}),
        json!({"type":"web_search_call","id":"ws_2","status":"completed",
            "action":{"type":"open_page","url":"https://blog.rust-lang.org/releases/"}}),
    ]);
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row.kind == ItemKind::Tool));
    assert_eq!(rows[0].id, "ws_1");
    assert_eq!(rows[0].state, ItemState::Running);
    let done = rows[1].tool.as_ref().unwrap();
    assert_eq!(rows[1].state, ItemState::Complete);
    assert_eq!(done.name, "web_search");
    assert_eq!(done.arguments["query"], "latest rust");
    assert_eq!(
        done.output.as_deref(),
        Some("https://blog.rust-lang.org/releases/\nhttps://github.com/rust-lang/rust/releases")
    );
    let opened = rows[2].tool.as_ref().unwrap();
    assert_eq!(opened.name, "open_page");
    assert_eq!(
        opened.arguments["url"],
        "https://blog.rust-lang.org/releases/"
    );
}

#[test]
fn an_anthropic_search_and_its_code_execution_complete_by_tool_use_id() {
    let block = |id: &str, block: Value| json!({"type":"anthropic_block","id":id,"block":block});
    let rows = shown(&[
        block(
            "m:0",
            json!({"type":"server_tool_use","id":"srv_code","name":"code_execution","input":{"code":"search()"}}),
        ),
        block(
            "m:1",
            json!({"type":"server_tool_use","id":"srv_search","name":"web_search","input":{"query":"latest rust"},
                "caller":{"type":"code_execution_20260120","tool_id":"srv_code"}}),
        ),
        block(
            "m:2",
            json!({"type":"web_search_tool_result","tool_use_id":"srv_search","content":[
                {"type":"web_search_result","title":"Rust Blog","url":"https://blog.rust-lang.org/","encrypted_content":"x"}]}),
        ),
        block(
            "m:3",
            json!({"type":"code_execution_tool_result","tool_use_id":"srv_code",
                "content":{"type":"encrypted_code_execution_result","encrypted_stdout":"x"}}),
        ),
        json!({"type":"anthropic_pause","id":"m:pause"}),
    ]);
    assert_eq!(rows.len(), 4, "the pause marker shows nothing");
    assert_eq!(rows[1].id, "srv_search");
    assert_eq!(rows[1].state, ItemState::Running);
    assert_eq!(rows[2].id, "srv_search");
    assert_eq!(rows[2].state, ItemState::Complete);
    let search = rows[2].tool.as_ref().unwrap();
    assert_eq!(search.name, "web_search");
    assert_eq!(search.arguments["query"], "latest rust");
    assert_eq!(
        search.output.as_deref(),
        Some("Rust Blog — https://blog.rust-lang.org/")
    );
    assert_eq!(rows[3].id, "srv_code");
    assert_eq!(rows[3].tool.as_ref().unwrap().name, "code_execution");
    assert_eq!(rows[3].state, ItemState::Complete);
}

#[test]
fn citations_not_already_linked_become_a_sources_line_of_links() {
    let rows = shown(&[
        json!({"type":"message","id":"m:5","role":"assistant","content":[
        {"type":"output_text","text":"Rust 1.99.1 is out ([blog](https://blog.rust-lang.org/a)).",
         "annotations":[
            {"type":"url_citation","url":"https://blog.rust-lang.org/a","title":"Rust Blog"},
            {"type":"url_citation","url":"https://releases.rs/","title":"Releases [rs]"},
            {"type":"url_citation","url":"https://releases.rs/","title":"Releases again"},
            {"type":"url_citation","url":"javascript:alert(1)","title":"bad"}]}]}),
    ]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, ItemKind::Assistant);
    assert_eq!(
        rows[0].text,
        "Rust 1.99.1 is out ([blog](https://blog.rust-lang.org/a)).\n\nSources: [Releases rs](<https://releases.rs/>)"
    );

    let plain = shown(&[json!({"type":"message","id":"m:6","role":"assistant",
        "content":[{"type":"output_text","text":"No citations."}]})]);
    assert_eq!(plain[0].text, "No citations.");
}

/// A citation as an OpenAI model writes it, before the provider resolves it.
fn marker(reference: &str) -> String {
    format!("\u{e200}cite\u{e202}{reference}\u{e201}")
}

fn answer(id: &str, text: &str) -> Value {
    json!({"type":"message","id":id,"role":"assistant",
        "content":[{"type":"output_text","text":text}]})
}

fn opened(id: &str, action: &str, url: &str) -> Value {
    json!({"type":"web_search_call","id":id,"status":"completed",
        "action":{"type":action,"url":url}})
}

#[test]
fn an_answer_with_unresolved_citation_markers_drops_them_and_links_the_pages_the_turn_opened() {
    let text = format!(
        "Streaming makes that credible. {}\n\nIt is unmeasured{} here. {} {}",
        marker("turn781453view0"),
        marker("turn907371view0"),
        marker("turn907371view1\u{e202}turn907371search2"),
        marker("turn1view0"),
    );
    let rows = shown(&[
        json!({"type":"web_search_call","id":"ws_1","status":"completed",
            "action":{"type":"search","query":"omni","sources":[
                {"type":"url","url":"https://search.example/only-listed"}]}}),
        opened("ws_2", "open_page", "https://papers.example/omni/"),
        opened("ws_3", "find_in_page", "https://docs.example/latency[1]"),
        opened("ws_4", "open_page", "https://papers.example/omni/"),
        json!({"type":"web_search_call","id":"ws_5","status":"in_progress",
            "action":{"type":"open_page","url":"https://never.example/finished"}}),
        opened("ws_6", "open_page", "file:///etc/hosts"),
        // Pages that did not open were not read.
        json!({"type":"web_search_call","id":"ws_7","status":"failed",
            "action":{"type":"open_page","url":"https://failed.example/page"}}),
        json!({"type":"web_search_call","id":"ws_8","status":"incomplete",
            "action":{"type":"find_in_page","url":"https://incomplete.example/page"}}),
        answer("m:1", &text),
    ]);
    assert_eq!(
        rows.last().unwrap().text,
        "Streaming makes that credible.\n\nIt is unmeasured here.\n\nSources: \
         [docs.example/latency1](<https://docs.example/latency[1]>) · \
         [papers.example/omni](<https://papers.example/omni/>)"
    );
}

#[test]
fn only_an_answer_that_lost_markers_gains_the_opened_pages() {
    // The pages were opened; this answer cites nothing unresolved.
    let rows = shown(&[
        opened("ws_1", "open_page", "https://papers.example/omni"),
        answer("m:1", "Reading two papers first."),
    ]);
    assert_eq!(rows.last().unwrap().text, "Reading two papers first.");

    // Markers and no page: nothing to link, and nothing invented.
    let rows = shown(&[answer(
        "m:2",
        &format!("Unmeasured. {}", marker("turn0view0")),
    )]);
    assert_eq!(rows[0].text, "Unmeasured.");

    // A page the answer links itself, or an annotation names, is not repeated.
    let rows = shown(&[
        opened("ws_1", "open_page", "https://papers.example/omni"),
        opened("ws_2", "open_page", "https://docs.example/latency"),
        json!({"type":"message","id":"m:3","role":"assistant","content":[
            {"type":"output_text",
             "text":format!("See [the paper](https://papers.example/omni). {}", marker("turn0view1")),
             "annotations":[{"type":"url_citation","url":"https://docs.example/latency","title":"Latency"}]}]}),
    ]);
    assert_eq!(
        rows.last().unwrap().text,
        "See [the paper](https://papers.example/omni).\n\nSources: [Latency](<https://docs.example/latency>)"
    );
}

#[test]
fn text_that_only_resembles_a_marker_is_kept() {
    for text in [
        // Icon fonts draw these characters.
        "Branch \u{e200} main \u{e201} ahead",
        "\u{e200}Cite\u{e202}turn0view0\u{e201}",
        "\u{e200}\u{e202}turn0view0\u{e201}",
        "\u{e200}cite turn0view0\u{e201}",
        // Never closed: the rest is the answer's own text.
        "An answer \u{e200}cite\u{e202}turn0view0 that goes on",
        "\u{e200}cite\u{e202}turn0\nview0\u{e201}",
    ] {
        assert_eq!(shown(&[answer("m:1", text)])[0].text, text, "{text:?}");
    }
    for reference in [
        "x".repeat(513),
        // 512 characters, but 514 bytes.
        format!("{}\u{e202}x", "x".repeat(510)),
    ] {
        let long = marker(&reference);
        assert_eq!(shown(&[answer("m:1", &long)])[0].text, long);
    }
    // The longest reference a marker may carry: 512 bytes.
    for reference in ["x".repeat(512), format!("{}\u{e202}", "x".repeat(509))] {
        let text = format!("Kept. {}", marker(&reference));
        assert_eq!(shown(&[answer("m:1", &text)])[0].text, "Kept.");
    }
}

#[test]
fn a_replayed_history_links_only_the_pages_of_the_answers_own_turn() {
    let user = |id: &str| {
        json!({"type":"message","id":id,"role":"user",
            "content":[{"type":"input_text","text":"Next question"}]})
    };
    let mut calls = HashMap::new();
    let rows: Vec<crate::model::Item> = [
        user("u:1"),
        opened("ws_1", "open_page", "https://first.example/turn"),
        answer("m:1", &format!("First. {}", marker("turn0view0"))),
        user("u:2"),
        opened("ws_2", "open_page", "https://second.example/turn"),
        answer("m:2", &format!("Second. {}", marker("turn1view0"))),
    ]
    .iter()
    .flat_map(|item| {
        let item: Item = serde_json::from_value(item.clone()).unwrap();
        ui_items("t", &item, &mut calls, true)
    })
    .filter(|row| row.kind == ItemKind::Assistant)
    .collect();
    assert_eq!(
        rows[0].text,
        "First.\n\nSources: [first.example/turn](<https://first.example/turn>)"
    );
    assert_eq!(
        rows[1].text,
        "Second.\n\nSources: [second.example/turn](<https://second.example/turn>)"
    );
}

#[tokio::test]
async fn a_live_sessions_next_turn_links_only_the_pages_it_opened_itself() -> anyhow::Result<()> {
    use anyhow::Context;
    use river_pilot_harness::{Event, Status};
    use tokio::sync::{mpsc, oneshot};

    let (root, core) = crate::session_tests::core()?;
    let id = uuid::Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &id,
        "Two turns, one session",
        crate::model::Workspace {
            cwd: root.path().to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let (session, events) = mpsc::channel(8);
    let forwarder = tokio::spawn(crate::agent::forward(
        core.clone(),
        id.clone(),
        1,
        core.state.agent.kill_epoch(&id),
        1_000,
        900,
        events,
    ));
    let send = |event: Event| {
        let session = session.clone();
        async move {
            session
                .send(event)
                .await
                .ok()
                .context("the session's forwarder ended early")
        }
    };
    for (page, message, url) in [
        ("ws_1", "m:1", "https://first.example/turn"),
        ("ws_2", "m:2", "https://second.example/turn"),
    ] {
        send(Event::Status(Status::Running)).await?;
        for item in [
            opened(page, "open_page", url),
            // A call of its own between the search and the answer.
            json!({"type":"function_call","call_id":format!("call-{page}"),"name":"bash","arguments":"{}"}),
            json!({"type":"function_call_output","call_id":format!("call-{page}"),"output":"ok"}),
            answer(message, &format!("Answered. {}", marker("turn0view0"))),
        ] {
            let (receipt, recorded) = oneshot::channel();
            send(Event::Persist {
                item: serde_json::from_value(item)?,
                replace_tool_output: false,
                receipt,
            })
            .await?;
            recorded.await??;
        }
        send(Event::Status(Status::Idle)).await?;
    }
    drop(session);
    tokio::time::timeout(std::time::Duration::from_secs(10), forwarder).await??;

    let text = |message: &str| {
        core.state.store.lock().conn.query_row(
            "SELECT json_extract(body,'$.text') FROM items WHERE thread_id=?1 AND id=?2",
            [id.as_str(), message],
            |row| row.get::<_, String>(0),
        )
    };
    assert_eq!(
        text("m:1")?,
        "Answered.\n\nSources: [first.example/turn](<https://first.example/turn>)"
    );
    assert_eq!(
        text("m:2")?,
        "Answered.\n\nSources: [second.example/turn](<https://second.example/turn>)"
    );
    Ok(())
}

#[test]
fn a_streaming_answer_never_shows_any_part_of_a_marker_while_it_arrives() {
    use crate::hosted_search::without_markers;
    let text = format!(
        "Credible. {} Still unmeasured {}\n\nAnd \u{e200} an icon{}",
        marker("turn781453view0"),
        marker("turn907371view0"),
        marker("turn907371view1"),
    );
    let mut last = String::new();
    for end in (0..=text.len()).filter(|end| text.is_char_boundary(*end)) {
        let frame = without_markers(&text[..end], true);
        assert!(
            !frame.contains("cite") && !frame.contains("turn"),
            "{frame:?}"
        );
        // Each frame continues the last, but for the space before a marker.
        assert!(
            frame.starts_with(last.trim_end_matches(' ')),
            "{last:?} then {frame:?}"
        );
        last = frame;
    }
    assert_eq!(last, "Credible. Still unmeasured\n\nAnd \u{e200} an icon");
    assert_eq!(last, without_markers(&text, false));
}

#[test]
fn the_mode_decides_which_search_a_session_offers() {
    use crate::agent::{SearchOffer, search_offer};
    use crate::config::{SearchMode, WebSearchMode};
    let hosted = river_pilot_harness::HostedSearch::default();
    let unset = WebSearchMode::default();
    assert_eq!(
        search_offer(&unset, false, false),
        SearchOffer {
            hosted: Some(hosted.clone()),
            serper: false
        },
        "with no saved mode, provider-hosted search is on"
    );
    assert_eq!(
        search_offer(&unset, true, false),
        SearchOffer {
            hosted: Some(hosted.clone()),
            serper: true
        },
        "a saved Serper key serves models without hosted search"
    );

    let mode = |mode, serper_fallback| WebSearchMode {
        mode: Some(mode),
        serper_fallback,
        ..WebSearchMode::default()
    };
    assert_eq!(
        search_offer(&mode(SearchMode::Hosted, true), true, false),
        SearchOffer {
            hosted: Some(hosted.clone()),
            serper: true
        },
        "hosted with fallback lists Serper for models without hosted search"
    );
    assert_eq!(
        search_offer(&mode(SearchMode::Hosted, true), false, false),
        SearchOffer {
            hosted: Some(hosted.clone()),
            serper: false
        },
        "no key, no fallback"
    );
    assert_eq!(
        search_offer(&mode(SearchMode::Hosted, false), true, false),
        SearchOffer {
            hosted: Some(hosted),
            serper: false
        }
    );
    assert_eq!(
        search_offer(&mode(SearchMode::Serper, true), true, false),
        SearchOffer {
            hosted: None,
            serper: true
        }
    );
    assert_eq!(
        search_offer(&mode(SearchMode::Serper, true), false, false),
        SearchOffer::default(),
        "Serper without a key offers nothing"
    );
    assert_eq!(
        search_offer(&mode(SearchMode::None, true), true, false),
        SearchOffer::default()
    );

    // A signed-in account's search, offered only without a key.
    assert!(search_offer(&unset, false, true).serper);
    assert!(search_offer(&mode(SearchMode::Hosted, false), false, true).serper);
    assert!(search_offer(&mode(SearchMode::Serper, true), false, true).serper);
    assert_eq!(
        search_offer(&mode(SearchMode::None, true), false, true),
        SearchOffer::default(),
        "None turns every search off"
    );
}

#[test]
fn a_published_conversation_gets_no_search() {
    use crate::agent::SearchOffer;
    let offer = SearchOffer {
        hosted: Some(river_pilot_harness::HostedSearch::default()),
        serper: true,
    };
    assert_eq!(offer.for_session(true), SearchOffer::default());
    assert_eq!(offer.for_session(false), offer);
}
