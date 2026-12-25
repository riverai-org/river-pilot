use std::{collections::HashSet, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::post,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{mpsc, oneshot},
};

use crate::{
    AuthScheme, Credential, Endpoint, InteractionsClient, Item, ResponsesClient, RetryPolicy,
    compaction,
    interactions::{API_REVISION, COURSE_CORRECTION_NOTE, body, input},
    item::{Content, Role},
    responses::{Completion, Request, Retry, StreamEvent},
};

fn request() -> Request {
    Request {
        model: "gemini-4-argon".into(),
        instructions: "Stable instructions".into(),
        input: vec![Item::user_text("Run the tool")],
        tools: vec![
            json!({"type":"function","name":"read_file","description":"Read a file","parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]},"strict":false}),
        ],
        effort: Some("high".into()),
        thread: Some("local-thread".into()),
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    }
}

#[test]
fn function_call_preserves_argument_insertion_order() {
    use crate::item::{FunctionCall, FunctionCallOutput, FunctionCallOutputTag, FunctionCallTag};
    let raw_args =
        r#"{"path":"src/main.rs","old_string":"foo","new_string":"bar","replace_all":false}"#;
    let items = vec![
        Item::user_text("edit the file"),
        Item::FunctionCall(FunctionCall {
            kind: FunctionCallTag::FunctionCall,
            native_step: None,
            call_id: "call_1".into(),
            name: "edit_file".into(),
            arguments: raw_args.into(),
            id: Some("call_1".into()),
        }),
        Item::FunctionCallOutput(FunctionCallOutput {
            kind: FunctionCallOutputTag::FunctionCallOutput,
            is_error: false,
            call_id: "call_1".into(),
            output: "ok".into(),
            capture: None,
            exit_code: None,
        }),
    ];
    let steps = input(&items).expect("build Gemini input");
    let fn_call = steps
        .iter()
        .find(|step| step["type"] == "function_call")
        .expect("function_call step");
    let args = &fn_call["arguments"];
    let keys: Vec<&str> = args
        .as_object()
        .expect("function_call arguments object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        vec!["path", "old_string", "new_string", "replace_all"]
    );
}

fn events(tool_calls: bool) -> Vec<Value> {
    let mut events = vec![
        json!({"event_type":"interaction.created","interaction":{"id":"interaction_1","status":"in_progress"}}),
        json!({"event_type":"step.start","index":0,"step":{"type":"thought"}}),
        json!({"event_type":"step.delta","index":0,"delta":{"type":"thought_summary","content":{"type":"text","text":"Check files."}}}),
        json!({"event_type":"step.delta","index":0,"delta":{"type":"thought_signature","signature":"opaque-signature"}}),
        json!({"event_type":"step.stop","index":0}),
    ];
    if tool_calls {
        for (index, id, path) in [(1, "call_a", "one"), (2, "call_b", "two")] {
            events.extend([
                json!({"event_type":"step.start","index":index,"step":{"type":"function_call","id":id,"name":"read_file","arguments":{}}}),
                json!({"event_type":"step.delta","index":index,"delta":{"type":"arguments_delta","arguments":"{\"path\":"}}),
                json!({"event_type":"step.delta","index":index,"delta":{"type":"arguments_delta","arguments":format!("\"{path}\"}}")}}),
                json!({"event_type":"step.stop","index":index}),
            ]);
        }
    } else {
        events.extend([
            json!({"event_type":"step.start","index":1,"step":{"type":"model_output"}}),
            json!({"event_type":"step.delta","index":1,"delta":{"type":"text","text":"Réponse "}}),
            json!({"event_type":"step.delta","index":1,"delta":{"type":"text","text":"reçue"}}),
            json!({"event_type":"step.stop","index":1}),
        ]);
    }
    events.push(json!({"event_type":"interaction.completed","interaction":{"id":"interaction_1","status":if tool_calls {"requires_action"} else {"completed"},"usage":{"total_input_tokens":5000,"total_cached_tokens":4096,"total_output_tokens":90,"total_thought_tokens":245,"total_tokens":5335}}}));
    events
}

async fn parse(events: &[Value]) -> anyhow::Result<(Completion, Vec<StreamEvent>)> {
    let mut state = super::interactions::Steps::default();
    let (sink, mut receiver) = mpsc::channel(100);
    let mut completion = None;
    for event in events {
        completion = state.event(event, &sink).await?.or(completion);
    }
    drop(sink);
    let mut received = Vec::new();
    while let Some(event) = receiver.recv().await {
        received.push(event);
    }
    Ok((
        completion.ok_or_else(|| anyhow::anyhow!("No completion"))?,
        received,
    ))
}

#[test]
fn read_only_tools_are_omitted_so_a_summary_cannot_call_them() {
    let ordinary = body(&request()).unwrap();
    assert_eq!(ordinary["tools"].as_array().unwrap().len(), 1);
    let summary = body(&Request {
        tools_read_only: true,
        web_search: None,
        ..request()
    })
    .unwrap();
    assert_eq!(summary["tools"], json!([]));
    assert_eq!(
        summary["system_instruction"],
        ordinary["system_instruction"]
    );
    assert_eq!(summary["input"], ordinary["input"]);
}

#[tokio::test]
async fn streams_text_thoughts_and_usage() {
    let (completion, received) = parse(&events(false)).await.unwrap();
    assert_eq!(
        completion.items[1].assistant_text().as_deref(),
        Some("Réponse reçue")
    );
    assert_eq!(completion.usage.input_tokens, 5000);
    assert_eq!(completion.usage.cached_input_tokens, 4096);
    assert_eq!(completion.usage.output_tokens, 335);
    assert_eq!(completion.usage.reasoning_output_tokens, 245);
    assert_eq!(completion.usage.total_tokens, 5335);
    assert!(received.iter().any(|event| matches!(event, StreamEvent::ReasoningDelta { delta, .. } if delta == "Check files.")));
    assert_eq!(
        received
            .iter()
            .filter(|event| matches!(event, StreamEvent::TextDelta { .. }))
            .count(),
        2
    );
}

#[tokio::test]
async fn parallel_calls_and_error_text_round_trip_through_durable_history() {
    let (completion, received) = parse(&events(true)).await.unwrap();
    let mut request = request();
    request.input.extend(completion.items);
    request.input.extend([
        Item::tool_output("call_b", "Error: file does not exist", true),
        Item::function_call_output("call_a", "file contents"),
    ]);
    let encoded = serde_json::to_string(&request.input).unwrap();
    request.input = serde_json::from_str(&encoded).unwrap();
    let sent = body(&request).unwrap();
    assert_eq!(
        sent["input"][1],
        json!({"type":"thought","summary":[{"type":"text","text":"Check files."}],"signature":"opaque-signature"})
    );
    assert_eq!(sent["input"][2]["arguments"], json!({"path":"one"}));
    assert_eq!(sent["input"][3]["arguments"], json!({"path":"two"}));
    assert_eq!(sent["input"][4]["call_id"], "call_b");
    assert_eq!(sent["input"][4]["result"], "Error: file does not exist");
    assert_eq!(sent["input"][4]["is_error"], true);
    assert!(
        request.body()["input"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item.get("is_error").is_none() && item.get("native_step").is_none())
    );
    assert_eq!(sent["input"][5]["call_id"], "call_a");
    assert_eq!(sent["input"][5]["name"], "read_file");
    assert_eq!(
        received
            .iter()
            .filter(|event| matches!(event, StreamEvent::ArgumentsDelta { .. }))
            .count(),
        4
    );
    assert!(
        received
            .iter()
            .filter_map(|event| match event {
                StreamEvent::ItemAdded(Item::FunctionCall(call)) => Some(call),
                _ => None,
            })
            .all(|call| call.arguments.is_empty())
    );
    assert!(
        !sent
            .to_string()
            .contains("opaque-signature\",\"type\":\"reasoning")
    );
}

#[tokio::test]
async fn stateless_streams_use_distinct_local_ids_and_preserve_function_signatures() {
    let mut stream = events(true);
    for event in &mut stream {
        if event.get("interaction").is_some() {
            event["interaction"]["id"] = json!("");
        }
        if event["step"]["type"] == "function_call" {
            event["step"]["signature"] = json!("function-signature");
        }
    }
    let (first, _) = parse(&stream).await.unwrap();
    let (second, _) = parse(&stream).await.unwrap();
    assert!(!first.response_id.is_empty());
    assert_ne!(first.response_id, second.response_id);
    let saved = serde_json::to_string(&first.items).unwrap();
    let restored: Vec<Item> = serde_json::from_str(&saved).unwrap();
    assert_eq!(
        input(&restored).unwrap()[1]["signature"],
        "function-signature"
    );
    for event in &mut stream {
        if let Some(interaction) = event.get_mut("interaction") {
            interaction.as_object_mut().unwrap().remove("id");
        }
    }
    assert!(parse(&stream).await.is_ok());
}

#[tokio::test]
async fn late_tool_results_keep_the_previous_prefix_stable() {
    let (completion, _) = parse(&events(true)).await.unwrap();
    let mut request = request();
    request.input.extend(completion.items);
    request
        .input
        .push(Item::user_text("Proceed with independent work"));
    let first = body(&request).unwrap();
    request
        .input
        .push(Item::function_call_output("call_a", "late result"));
    let second = body(&request).unwrap();
    let prefix = first["input"].as_array().unwrap();
    assert_eq!(&second["input"].as_array().unwrap()[..prefix.len()], prefix);
    assert_eq!(
        second["input"].as_array().unwrap().last().unwrap()["type"],
        "user_input"
    );
    assert_eq!(first["input"][4]["type"], "function_result");
    assert_eq!(first["input"][5]["type"], "function_result");
}

#[tokio::test]
async fn running_tool_placeholders_replay_as_the_same_prefix_after_another_response() {
    let (calls, _) = parse(&events(true)).await.unwrap();
    let mut request = request();
    request.input.extend(calls.items);
    let mut sampling = request.clone();
    sampling.input.extend([
        Item::function_call_output("call_a", crate::context::RUNNING_PLACEHOLDER),
        Item::function_call_output("call_b", crate::context::RUNNING_PLACEHOLDER),
    ]);
    let first = body(&sampling).unwrap();
    let mut next = events(false);
    for event in &mut next {
        if event.get("interaction").is_some() {
            event["interaction"]["id"] = json!("interaction_2");
        }
    }
    request.input.extend(parse(&next).await.unwrap().0.items);
    request
        .input
        .push(Item::function_call_output("call_a", "late result"));
    let second = body(&request).unwrap();
    let prefix = first["input"].as_array().unwrap();
    assert_eq!(&second["input"].as_array().unwrap()[..prefix.len()], prefix);
}

#[tokio::test]
async fn late_tool_result_between_parallel_outputs_does_not_split_function_results() {
    let (first_calls, _) = parse(&events(true)).await.unwrap();
    let mut second_stream = events(true);
    for event in &mut second_stream {
        if event.get("interaction").is_some() {
            event["interaction"]["id"] = json!("interaction_2");
        }
        if event["step"]["id"] == "call_a" {
            event["step"]["id"] = json!("call_c");
        } else if event["step"]["id"] == "call_b" {
            event["step"]["id"] = json!("call_d");
        }
    }
    let (second_calls, _) = parse(&second_stream).await.unwrap();

    let mut request = request();
    request.input.extend(first_calls.items);
    request
        .input
        .push(Item::function_call_output("call_b", "first turn b"));
    // call_a is still running when interaction_2 emits two new calls.
    request.input.extend(second_calls.items);
    request.input.extend([
        Item::function_call_output("call_c", "second turn c"),
        Item::function_call_output("call_a", "late result from first turn"),
        Item::function_call_output("call_d", crate::context::RUNNING_PLACEHOLDER),
    ]);

    let first = body(&request).unwrap();
    let steps = first["input"].as_array().unwrap();
    let types: Vec<&str> = steps
        .iter()
        .map(|step| step["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        vec![
            "user_input",
            "thought",
            "function_call",
            "function_call",
            "function_result",
            "function_result",
            "thought",
            "function_call",
            "function_call",
            "function_result",
            "function_result",
            "user_input",
        ]
    );
    assert_eq!(steps[9]["call_id"], "call_c");
    assert_eq!(steps[10]["call_id"], "call_d");
    assert_eq!(steps[10]["result"], crate::context::RUNNING_PLACEHOLDER);
    assert!(
        steps[11]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("call_a")
    );

    // Prefix stays identical when a later response arrives and call_d finishes.
    let mut third_stream = events(false);
    for event in &mut third_stream {
        if event.get("interaction").is_some() {
            event["interaction"]["id"] = json!("interaction_3");
        }
    }
    request
        .input
        .extend(parse(&third_stream).await.unwrap().0.items);
    request.input.push(Item::function_call_output(
        "call_d",
        "late result from second turn",
    ));
    let second = body(&request).unwrap();
    let second_steps = second["input"].as_array().unwrap();
    assert_eq!(&second_steps[..steps.len()], steps);
    assert_eq!(second_steps.last().unwrap()["type"], "user_input");
}

#[tokio::test]
async fn late_tool_result_before_any_current_output_and_before_flush_keeps_results_contiguous() {
    let (calls, _) = parse(&events(true)).await.unwrap();
    let mut request = request();
    request.input.extend(calls.items.clone());
    request.input.extend([
        Item::function_call_output("call_old", "late from earlier"),
        Item::function_call_output("call_a", "a result"),
        Item::user_text("steer"),
    ]);

    let steps = input(&request.input).unwrap();
    let types: Vec<&str> = steps
        .iter()
        .map(|step| step["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        vec![
            "user_input",
            "thought",
            "function_call",
            "function_call",
            "function_result",
            "function_result",
            "user_input",
            "user_input",
        ]
    );
    assert_eq!(steps[4]["call_id"], "call_a");
    assert_eq!(steps[5]["call_id"], "call_b");
    assert_eq!(steps[5]["result"], crate::context::RUNNING_PLACEHOLDER);
    assert!(
        steps[6]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("call_old")
    );
    assert_eq!(steps[7]["content"][0]["text"], "steer");
}

#[test]
fn non_gemini_model_turn_after_partial_outputs_flushes_pending_calls() {
    let items = vec![
        Item::user_text("start"),
        serde_json::from_value(json!({
            "type": "function_call",
            "call_id": "call_1",
            "name": "read_file",
            "arguments": "{\"path\":\"a\"}"
        }))
        .unwrap(),
        serde_json::from_value(json!({
            "type": "function_call",
            "call_id": "call_2",
            "name": "read_file",
            "arguments": "{\"path\":\"b\"}"
        }))
        .unwrap(),
        Item::function_call_output("call_1", "done"),
        Item::function_call_output("call_old", "late"),
        serde_json::from_value(json!({
            "type": "function_call",
            "call_id": "call_3",
            "name": "read_file",
            "arguments": "{\"path\":\"c\"}"
        }))
        .unwrap(),
        Item::function_call_output("call_3", "done 3"),
    ];
    let steps = input(&items).unwrap();
    let types: Vec<&str> = steps
        .iter()
        .map(|step| step["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        vec![
            "user_input",
            "thought",
            "function_call",
            "function_call",
            "function_result",
            "function_result",
            "user_input",
            "thought",
            "function_call",
            "function_result",
        ]
    );
    assert_eq!(steps[4]["call_id"], "call_1");
    assert_eq!(steps[5]["call_id"], "call_2");
    assert_eq!(steps[5]["result"], crate::context::RUNNING_PLACEHOLDER);
    assert_eq!(steps[8]["id"], "call_3");
    assert_eq!(steps[9]["call_id"], "call_3");
}

/// A thread that switches from GPT to Gemini mid-turn sends GPT's calls in
/// Gemini's current turn, where Gemini checks the first call of each step
/// for a thought signature and refuses the request without one (documented
/// as an HTTP 400; a streamed request gets an `error` event,
/// `invalid_request`, "Function call is missing a thought_signature").
/// Each step of another provider's calls goes after a thought step carrying
/// the dummy Google documents for that case; its reasoning is not sent.
#[tokio::test]
async fn foreign_tool_calls_follow_the_documented_dummy_signature() {
    let call = |id: &str, call_id: &str, path: &str| -> Item {
        serde_json::from_value(json!({"type":"function_call","id":id,"call_id":call_id,"name":"read_file","arguments":json!({"path":path}).to_string()})).unwrap()
    };
    let gpt: Vec<Item> = vec![
        Item::user_text("Read the files"),
        serde_json::from_value(json!({"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"Read one first."}],"encrypted_content":"openai-encrypted","source":"openai"})).unwrap(),
        serde_json::from_value(json!({"type":"message","id":"msg_1","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"Reading one."}]})).unwrap(),
        call("fc_1", "call_1", "one"),
        Item::function_call_output("call_1", "first"),
        serde_json::from_value(json!({"type":"reasoning","id":"rs_2","summary":[],"encrypted_content":"openai-encrypted-2","source":"openai"})).unwrap(),
        call("fc_2", "call_2", "two"),
        call("fc_3", "call_3", "three"),
        Item::tool_output("call_2", "Error: file does not exist", true),
        Item::function_call_output("call_3", "third"),
    ];
    let (gemini, _) = parse(&events(true)).await.unwrap();
    let mut history = gpt.clone();
    history.extend(gemini.items.iter().cloned());
    history.extend([
        Item::function_call_output("call_a", "a"),
        Item::function_call_output("call_b", "b"),
    ]);
    let request = Request {
        input: history,
        ..request()
    };
    let sent = body(&request).unwrap();
    let steps = sent["input"].as_array().unwrap();
    let dummy = json!({"type":"thought","signature":"skip_thought_signature_validator"});
    assert_eq!(
        steps[..11],
        [
            json!({"type":"user_input","content":[{"type":"text","text":"Read the files"}]}),
            json!({"type":"model_output","content":[{"type":"text","text":"Reading one."}]}),
            dummy.clone(),
            json!({"type":"function_call","id":"call_1","name":"read_file","arguments":{"path":"one"}}),
            json!({"type":"function_result","call_id":"call_1","name":"read_file","result":"first","is_error":false}),
            dummy.clone(),
            json!({"type":"function_call","id":"call_2","name":"read_file","arguments":{"path":"two"}}),
            json!({"type":"function_call","id":"call_3","name":"read_file","arguments":{"path":"three"}}),
            json!({"type":"function_result","call_id":"call_2","name":"read_file","result":"Error: file does not exist","is_error":true}),
            json!({"type":"function_result","call_id":"call_3","name":"read_file","result":"third","is_error":false}),
            json!({"type":"thought","summary":[{"type":"text","text":"Check files."}],"signature":"opaque-signature"}),
        ]
    );
    assert!(!sent.to_string().contains("openai-encrypted"));
    // Gemini's own turn after the switch goes as it would alone.
    let mut alone = vec![Item::user_text("Read the files")];
    alone.extend(gemini.items);
    alone.extend([
        Item::function_call_output("call_a", "a"),
        Item::function_call_output("call_b", "b"),
    ]);
    assert_eq!(steps[10..], input(&alone).unwrap()[1..]);
    assert_eq!(steps.iter().filter(|step| **step == dummy).count(), 2);
}

/// Text between two of another provider's calls in one response keeps them
/// in one step for Gemini's check, but each was sent after its own dummy
/// before; a dummy is not the step's own signature, so both keep theirs and
/// a thread that already holds such a response keeps its cached prefix.
#[test]
fn foreign_calls_split_by_text_each_keep_their_dummy() {
    let call = |id: &str, call_id: &str, path: &str| -> Item {
        serde_json::from_value(json!({"type":"function_call","id":id,"call_id":call_id,"name":"read_file","arguments":json!({"path":path}).to_string()})).unwrap()
    };
    let history = vec![
        Item::user_text("Read the files"),
        call("fc_1", "call_1", "one"),
        serde_json::from_value(json!({"type":"message","id":"msg_1","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"And the other one."}]})).unwrap(),
        call("fc_2", "call_2", "two"),
        Item::function_call_output("call_1", "first"),
        Item::function_call_output("call_2", "second"),
    ];
    let dummy = json!({"type":"thought","signature":"skip_thought_signature_validator"});
    assert_eq!(
        input(&history).unwrap(),
        [
            json!({"type":"user_input","content":[{"type":"text","text":"Read the files"}]}),
            dummy.clone(),
            json!({"type":"function_call","id":"call_1","name":"read_file","arguments":{"path":"one"}}),
            json!({"type":"model_output","content":[{"type":"text","text":"And the other one."}]}),
            dummy.clone(),
            json!({"type":"function_call","id":"call_2","name":"read_file","arguments":{"path":"two"}}),
            json!({"type":"function_result","call_id":"call_1","name":"read_file","result":"first","is_error":false}),
            json!({"type":"function_result","call_id":"call_2","name":"read_file","result":"second","is_error":false}),
        ]
    );
}

/// A thread that only ever ran on Gemini sends exactly what it sent before
/// foreign calls were signed: its thoughts, calls and outputs as received.
#[tokio::test]
async fn gemini_only_history_is_sent_unchanged() {
    let (first, _) = parse(&events(true)).await.unwrap();
    let mut second_stream = events(false);
    for event in &mut second_stream {
        if event.get("interaction").is_some() {
            event["interaction"]["id"] = json!("interaction_2");
        }
    }
    let (second, _) = parse(&second_stream).await.unwrap();
    let mut history = vec![Item::user_text("Run the tool")];
    history.extend(first.items);
    // A Gemini call stored without its native step is rebuilt, unsigned,
    // as before.
    if let Item::FunctionCall(call) = &mut history[3] {
        call.native_step = None;
    }
    history.extend([
        Item::function_call_output("call_a", "a"),
        Item::tool_output("call_b", "b failed", true),
    ]);
    history.extend(second.items);
    history.push(Item::user_text("Thanks"));
    let sent = body(&Request {
        input: history,
        ..request()
    })
    .unwrap();
    assert_eq!(
        serde_json::to_string(&sent["input"]).unwrap(),
        concat!(
            r#"[{"type":"user_input","content":[{"type":"text","text":"Run the tool"}]},"#,
            r#"{"type":"thought","summary":[{"type":"text","text":"Check files."}],"signature":"opaque-signature"},"#,
            r#"{"type":"function_call","id":"call_a","name":"read_file","arguments":{"path":"one"}},"#,
            r#"{"type":"function_call","id":"call_b","name":"read_file","arguments":{"path":"two"}},"#,
            r#"{"type":"function_result","call_id":"call_a","name":"read_file","result":"a","is_error":false},"#,
            r#"{"type":"function_result","call_id":"call_b","name":"read_file","result":"b failed","is_error":true},"#,
            r#"{"type":"thought","summary":[{"type":"text","text":"Check files."}],"signature":"opaque-signature"},"#,
            r#"{"type":"model_output","content":[{"type":"text","text":"Réponse reçue"}]},"#,
            r#"{"type":"user_input","content":[{"type":"text","text":"Thanks"}]}]"#,
        )
    );
}

/// The first call of each step in `steps` that no signature precedes within
/// that step: what Gemini 3 and later refuse in the current turn. A step is
/// the model's run of steps between user inputs and function results; a
/// thought with a signature (the dummy too) or a call carrying its own
/// signs it.
fn unsigned_steps(steps: &[Value]) -> Vec<usize> {
    let mut unsigned = Vec::new();
    let mut signed = false;
    for (index, step) in steps.iter().enumerate() {
        let signature = step["signature"]
            .as_str()
            .is_some_and(|signature| !signature.is_empty());
        match step["type"].as_str() {
            Some("user_input" | "function_result") => signed = false,
            Some("function_call") if !signed && !signature => {
                unsigned.push(index);
                signed = true;
            }
            Some("thought" | "function_call") => signed |= signature,
            _ => {}
        }
    }
    unsigned
}

/// One Gemini interaction streaming `steps` whole, each in its own
/// `step.start`.
fn interaction(id: &str, steps: &[Value]) -> Vec<Value> {
    let calls = steps.iter().any(|step| step["type"] == "function_call");
    let mut events = vec![
        json!({"event_type":"interaction.created","interaction":{"id":id,"status":"in_progress"}}),
    ];
    for (index, step) in steps.iter().enumerate() {
        events.extend([
            json!({"event_type":"step.start","index":index,"step":step}),
            json!({"event_type":"step.stop","index":index}),
        ]);
    }
    events.push(json!({"event_type":"interaction.completed","interaction":{"id":id,"status":if calls {"requires_action"} else {"completed"},"usage":{}}}));
    events
}

fn gemini_call(id: &str, path: &str) -> Value {
    json!({"type":"function_call","id":id,"name":"read_file","arguments":{"path":path}})
}

fn dummy() -> Value {
    json!({"type":"thought","signature":"skip_thought_signature_validator"})
}

/// Gemini's own calls from a response with no thought step, as a model
/// that did not think makes them, carry no signature. A thread that moves
/// from such a model to Gemini 3 or later mid-turn sends them in the
/// current turn, where Gemini refuses them as it does another provider's,
/// so their step follows the dummy too. A step Gemini signed goes as it
/// would alone.
#[tokio::test]
async fn gemini_calls_without_a_thought_follow_the_dummy_signature() {
    let (thoughtless, _) = parse(&interaction(
        "interaction_1",
        &[gemini_call("call_a", "one"), gemini_call("call_b", "two")],
    ))
    .await
    .unwrap();
    let (signed, _) = parse(&interaction(
        "interaction_2",
        &[
            json!({"type":"thought","signature":"opaque-signature","summary":[]}),
            gemini_call("call_c", "three"),
        ],
    ))
    .await
    .unwrap();
    let mut history = vec![Item::user_text("Run the tool")];
    history.extend(thoughtless.items);
    history.extend([
        Item::function_call_output("call_a", "a"),
        Item::function_call_output("call_b", "b"),
    ]);
    history.extend(signed.items);
    history.push(Item::function_call_output("call_c", "c"));
    let steps = input(&history).unwrap();
    assert_eq!(
        steps,
        [
            json!({"type":"user_input","content":[{"type":"text","text":"Run the tool"}]}),
            dummy(),
            gemini_call("call_a", "one"),
            gemini_call("call_b", "two"),
            json!({"type":"function_result","call_id":"call_a","name":"read_file","result":"a","is_error":false}),
            json!({"type":"function_result","call_id":"call_b","name":"read_file","result":"b","is_error":false}),
            json!({"type":"thought","signature":"opaque-signature","summary":[]}),
            gemini_call("call_c", "three"),
            json!({"type":"function_result","call_id":"call_c","name":"read_file","result":"c","is_error":false}),
        ]
    );
    assert_eq!(unsigned_steps(&steps), Vec::<usize>::new());
}

/// A restart while a parallel run's calls ran leaves them without results,
/// and restoring the history repairs each with one right after its own
/// call. That splits the run into two steps; Gemini signed only the first,
/// so the second follows the dummy.
#[tokio::test]
async fn a_parallel_run_split_by_repaired_results_signs_its_second_step() {
    let (calls, _) = parse(&events(true)).await.unwrap();
    let mut history = vec![Item::user_text("Run the tool")];
    history.extend(calls.items);
    assert_eq!(compaction::repair(&mut history, &HashSet::new()), 2);
    let steps = input(&history).unwrap();
    let types: Vec<&str> = steps
        .iter()
        .map(|step| step["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        [
            "user_input",
            "thought",
            "function_call",
            "function_result",
            "thought",
            "function_call",
            "function_result",
        ]
    );
    assert_eq!(steps[1]["signature"], "opaque-signature");
    assert_eq!(steps[3]["result"], compaction::INTERRUPTED);
    assert_eq!(steps[4], dummy());
    assert_eq!(steps[5]["id"], "call_b");
    assert_eq!(unsigned_steps(&steps), Vec::<usize>::new());
}

/// Every step Gemini signed goes exactly as received, wherever it put the
/// signature: on a thought ahead of text and the call after it, on a thought
/// ahead of parallel calls, or on a call that carries its own. No dummy
/// joins them, so a thread that only ran on Gemini 3 or later sends the
/// bytes it sent before.
#[tokio::test]
async fn signed_gemini_steps_get_no_dummy_wherever_the_signature_is() {
    let mut history = vec![Item::user_text("Run the tool")];
    for (id, steps, results) in [
        (
            "interaction_1",
            vec![
                json!({"type":"thought","signature":"signature-1","summary":[{"type":"text","text":"One first."}]}),
                json!({"type":"model_output","content":[{"type":"text","text":"Reading one."}]}),
                gemini_call("call_a", "one"),
            ],
            vec!["call_a"],
        ),
        (
            "interaction_2",
            vec![
                json!({"type":"function_call","id":"call_b","name":"read_file","arguments":{"path":"two"},"signature":"signature-2"}),
            ],
            vec!["call_b"],
        ),
        (
            "interaction_3",
            vec![
                json!({"type":"thought","signature":"signature-3","summary":[]}),
                gemini_call("call_c", "three"),
                gemini_call("call_d", "four"),
            ],
            vec!["call_d", "call_c"],
        ),
        (
            "interaction_4",
            vec![
                json!({"type":"thought","signature":"signature-4","summary":[]}),
                json!({"type":"model_output","content":[{"type":"text","text":"Done."}]}),
            ],
            vec![],
        ),
    ] {
        history.extend(parse(&interaction(id, &steps)).await.unwrap().0.items);
        history.extend(
            results
                .into_iter()
                .map(|call| Item::function_call_output(call, format!("{call} result"))),
        );
    }
    history.push(Item::user_text("Thanks"));
    let sent = body(&Request {
        input: history,
        ..request()
    })
    .unwrap();
    assert_eq!(
        serde_json::to_string(&sent["input"]).unwrap(),
        concat!(
            r#"[{"type":"user_input","content":[{"type":"text","text":"Run the tool"}]},"#,
            r#"{"type":"thought","signature":"signature-1","summary":[{"type":"text","text":"One first."}]},"#,
            r#"{"type":"model_output","content":[{"type":"text","text":"Reading one."}]},"#,
            r#"{"type":"function_call","id":"call_a","name":"read_file","arguments":{"path":"one"}},"#,
            r#"{"type":"function_result","call_id":"call_a","name":"read_file","result":"call_a result","is_error":false},"#,
            r#"{"type":"function_call","id":"call_b","name":"read_file","arguments":{"path":"two"},"signature":"signature-2"},"#,
            r#"{"type":"function_result","call_id":"call_b","name":"read_file","result":"call_b result","is_error":false},"#,
            r#"{"type":"thought","signature":"signature-3","summary":[]},"#,
            r#"{"type":"function_call","id":"call_c","name":"read_file","arguments":{"path":"three"}},"#,
            r#"{"type":"function_call","id":"call_d","name":"read_file","arguments":{"path":"four"}},"#,
            r#"{"type":"function_result","call_id":"call_d","name":"read_file","result":"call_d result","is_error":false},"#,
            r#"{"type":"function_result","call_id":"call_c","name":"read_file","result":"call_c result","is_error":false},"#,
            r#"{"type":"thought","signature":"signature-4","summary":[]},"#,
            r#"{"type":"model_output","content":[{"type":"text","text":"Done."}]},"#,
            r#"{"type":"user_input","content":[{"type":"text","text":"Thanks"}]}]"#,
        )
    );
}

/// Gemini caches a prompt by its prefix, so each request must repeat the
/// one before it byte for byte. Whether a call's step follows the dummy
/// depends on the stored items up to that call alone, not on which turn is
/// current, so after a thread moves from GPT to Gemini every request is a
/// byte prefix of the next.
#[tokio::test]
async fn each_request_after_a_provider_switch_is_a_byte_prefix_of_the_next() {
    let gpt_call = |id: &str, call_id: &str, path: &str| -> Item {
        serde_json::from_value(json!({"type":"function_call","id":id,"call_id":call_id,"name":"read_file","arguments":json!({"path":path}).to_string()})).unwrap()
    };
    let gpt_reasoning = |id: &str| -> Item {
        serde_json::from_value(json!({"type":"reasoning","id":id,"summary":[],"encrypted_content":"openai-encrypted","source":"openai"})).unwrap()
    };
    let mut history: Vec<Item> = vec![
        Item::user_text("Read the files"),
        gpt_reasoning("rs_1"),
        serde_json::from_value(json!({"type":"message","id":"msg_1","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"Reading one."}]})).unwrap(),
        gpt_call("fc_1", "call_1", "one"),
        Item::function_call_output("call_1", "first"),
        gpt_reasoning("rs_2"),
        gpt_call("fc_2", "call_2", "two"),
        gpt_call("fc_3", "call_3", "three"),
        Item::function_call_output("call_2", "second"),
        Item::function_call_output("call_3", "third"),
        Item::user_text("And the next one"),
        gpt_call("fc_4", "call_4", "four"),
        Item::function_call_output("call_4", "fourth"),
    ];
    // The thread moves to Gemini mid-turn: first a model that did not
    // think, then one that did.
    for (id, steps, results) in [
        (
            "interaction_1",
            vec![gemini_call("call_a", "five")],
            vec!["call_a"],
        ),
        (
            "interaction_2",
            vec![
                json!({"type":"thought","signature":"signature-2","summary":[]}),
                gemini_call("call_b", "six"),
                gemini_call("call_c", "seven"),
            ],
            vec!["call_b", "call_c"],
        ),
        (
            "interaction_3",
            vec![
                json!({"type":"thought","signature":"signature-3","summary":[]}),
                json!({"type":"model_output","content":[{"type":"text","text":"Read them all."}]}),
            ],
            vec![],
        ),
    ] {
        history.extend(parse(&interaction(id, &steps)).await.unwrap().0.items);
        history.extend(
            results
                .into_iter()
                .map(|call| Item::function_call_output(call, format!("{call} result"))),
        );
    }
    history.push(Item::user_text("Thanks"));
    history.extend(
        parse(&interaction(
            "interaction_4",
            &[gemini_call("call_d", "eight")],
        ))
        .await
        .unwrap()
        .0
        .items,
    );
    history.push(Item::function_call_output("call_d", "eighth"));
    let wire = |items: &[Item]| {
        let sent = body(&Request {
            input: items.to_vec(),
            ..request()
        })
        .unwrap();
        serde_json::to_string(&sent["input"]).unwrap()
    };
    let model = |item: &Item| match item {
        Item::Message(message) => message.role == Role::Assistant,
        Item::Reasoning(_) | Item::FunctionCall(_) => true,
        _ => false,
    };
    let whole = wire(&history);
    let mut requests = 0;
    for end in 1..history.len() {
        // A request went out wherever a model response starts.
        if !model(&history[end]) || model(&history[end - 1]) {
            continue;
        }
        let earlier = wire(&history[..end]);
        let open = earlier.strip_suffix(']').unwrap();
        assert!(
            whole.starts_with(open) && whole[open.len()..].starts_with(','),
            "the request before item {end} is not a prefix of the latest:\n{earlier}\n{whole}"
        );
        requests += 1;
    }
    assert_eq!(requests, 7);
    // One dummy for each GPT step and each thoughtless Gemini one.
    assert_eq!(whole.matches("skip_thought_signature_validator").count(), 5);
}

/// What reaches Gemini from an imported transcript or from a compaction
/// keeps every step's first call signed: imported calls are another
/// provider's, so their steps follow the dummy; clearing keeps Gemini's
/// thoughts and calls whole and leaves another provider's cleared calls
/// theirs; trimming and dropping turns take thoughts and calls together.
#[tokio::test]
async fn imported_and_compacted_histories_sign_every_step() {
    let rollout = [
        json!({"type":"session_meta","payload":{"cwd":"/work/repo"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Find the bug"}]}}),
        json!({"type":"response_item","payload":{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"gAAAA"}}),
        json!({"type":"response_item","payload":{"type":"function_call","call_id":"call_1","name":"shell","arguments":json!({"command":"x".repeat(2000)}).to_string()}}),
        json!({"type":"response_item","payload":{"type":"function_call","call_id":"call_2","name":"shell","arguments":"{\"command\":\"ls\"}"}}),
        json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"call_1","output":"one"}}),
        json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"call_2","output":"two"}}),
        json!({"type":"response_item","payload":{"type":"custom_tool_call","call_id":"call_3","name":"exec","input":"rg bug"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Found it."}]}}),
    ]
    .map(|line| line.to_string())
    .join("\n");
    let mut history = crate::import::parse_codex(&rollout).unwrap().items;
    history.push(Item::user_text("Fix it"));
    let long = "y".repeat(2000);
    let (signed, _) = parse(&interaction(
        "interaction_1",
        &[
            json!({"type":"thought","signature":"opaque-signature","summary":[]}),
            gemini_call("call_a", &long),
            gemini_call("call_b", "two"),
        ],
    ))
    .await
    .unwrap();
    history.extend(signed.items);
    history.extend([
        Item::function_call_output("call_old", "late"),
        Item::function_call_output("call_a", "a"),
        Item::function_call_output("call_b", "b"),
    ]);
    let cleared = compaction::clear_tools(&history, 0);
    let text = serde_json::to_string(&cleared).unwrap();
    assert!(!text.contains(&"x".repeat(2000)) && text.contains(&long));
    for (what, items) in [
        ("imported", history.clone()),
        ("cleared", cleared.clone()),
        ("trimmed", compaction::trim(&history)),
        ("bounded", compaction::bound(cleared, 1)),
    ] {
        let steps = input(&items).unwrap();
        assert_eq!(unsigned_steps(&steps), Vec::<usize>::new(), "{what}");
    }
}

#[tokio::test]
async fn signed_thoughts_and_arguments_survive_clear_but_not_trim_or_provider_switch() {
    let (completion, _) = parse(&events(true)).await.unwrap();
    let mut history = completion.items;
    if let Item::FunctionCall(call) = &mut history[1] {
        let arguments = json!({"path":"long".repeat(1000)});
        call.arguments = arguments.to_string();
        call.native_step.as_mut().unwrap()["arguments"] = arguments;
    }
    let cleared = compaction::clear_tools(&history, 0);
    assert_eq!(cleared, history);
    assert!(
        compaction::trim(&history)
            .iter()
            .all(|item| !matches!(item, Item::Reasoning(_) | Item::FunctionCall(_)))
    );
    let mut request = request();
    request.input.extend(history);
    let openai = request.body();
    assert!(!openai.to_string().contains("opaque-signature"));
    assert!(
        !crate::messages::body(&request)
            .unwrap()
            .to_string()
            .contains("opaque-signature")
    );
}

/// A turn that ran a tool, took a steer while the call ran, and later ended
/// with a reply, followed by the next turn's message.
fn steered_history() -> Vec<Item> {
    vec![
        Item::user_text("Run the tool"),
        serde_json::from_value(json!({
            "type": "function_call",
            "call_id": "call_1",
            "name": "read_file",
            "arguments": "{\"path\":\"a\"}"
        }))
        .unwrap(),
        Item::function_call_output("call_1", "contents"),
        Item::user_text("Read b instead"),
        Item::user(vec![Content::InputImage {
            image_url: "data:image/png;base64,AAAA".into(),
        }]),
        serde_json::from_value(json!({
            "type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"Read b."}]
        }))
        .unwrap(),
        Item::user_text("Next task"),
    ]
}

fn noted(step: &Value) -> bool {
    step["content"].as_array().is_some_and(|parts| {
        parts
            .iter()
            .any(|part| part["text"] == COURSE_CORRECTION_NOTE)
    })
}

#[test]
fn a_message_after_a_tool_step_is_marked_as_a_course_correction() {
    let mut request = request();
    request.input = steered_history();
    let steps = &body(&request).unwrap()["input"];
    let marked: Vec<&Value> = steps
        .as_array()
        .unwrap()
        .iter()
        .filter(|step| noted(step))
        .collect();
    assert_eq!(marked.len(), 1, "{steps:#}");
    assert_eq!(marked[0]["content"][0]["text"], "Read b instead");
    assert_eq!(
        marked[0]["content"].as_array().unwrap().last().unwrap()["text"],
        COURSE_CORRECTION_NOTE,
        "the note follows the message"
    );
    request.tools_read_only = true;
    assert!(
        !body(&request).unwrap()["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(noted),
        "a compaction summary has no turn to correct"
    );
}

#[test]
fn claude_and_astra_payloads_for_a_steered_turn_carry_no_course_correction() {
    let mut claude = request();
    claude.model = "claude-opus-5-5".into();
    claude.input = steered_history();
    assert_eq!(
        crate::messages::body(&claude).unwrap(),
        serde_json::from_str::<Value>(include_str!("fixtures/steered_turn_messages.json")).unwrap()
    );
    let mut astra = request();
    astra.model = "gpt-6-astra".into();
    astra.input = steered_history();
    assert_eq!(
        astra.body(),
        serde_json::from_str::<Value>(include_str!("fixtures/steered_turn_responses.json"))
            .unwrap()
    );
}

#[test]
fn native_body_uses_stateless_implicit_caching_and_native_tool_schema() {
    let mut request = request();
    request.model = "gemini-4-neon".into();
    request.effort = Some("xhigh".into());
    let native = body(&request).unwrap();
    assert_eq!(native["store"], false);
    assert_eq!(native["stream"], true);
    assert_eq!(native["response_format"], json!({"type":"text"}));
    assert_eq!(native["generation_config"]["thinking_level"], "xhigh");
    assert_eq!(native["generation_config"]["thinking_summaries"], "auto");
    assert!(native.get("previous_interaction_id").is_none());
    assert!(native.get("cache_control").is_none());
    assert!(native.get("prompt_cache_key").is_none());
    assert!(native["tools"][0].get("strict").is_none());
    assert_eq!(
        native["tools"][0]["parameters"],
        request.tools[0]["parameters"]
    );
    let again = body(&request).unwrap();
    assert_eq!(native, again);
    request.effort = Some("invalid".into());
    assert!(body(&request).is_err());
}

/// The body sends each of the API's thinking levels as it is: the effort
/// arrives as one the model takes (`Dialect::effort`), so `xhigh` reaches
/// only a model that thinks at it. The API has no level above `xhigh`, so a
/// `max` goes as `high`, and no effort sends no level.
#[test]
fn thinking_levels_go_as_they_are_and_max_as_high() {
    let mut request = request();
    for (effort, level) in [
        ("minimal", json!("minimal")),
        ("low", json!("low")),
        ("medium", json!("medium")),
        ("high", json!("high")),
        ("xhigh", json!("xhigh")),
        ("max", json!("high")),
        ("", Value::Null),
    ] {
        request.effort = Some(effort.into());
        assert_eq!(
            body(&request).unwrap()["generation_config"]["thinking_level"],
            level,
            "{effort}"
        );
    }
    request.effort = None;
    assert!(
        body(&request).unwrap()["generation_config"]
            .get("thinking_level")
            .is_none()
    );
}

#[test]
fn images_use_native_content_and_foreign_reasoning_is_not_replayed() {
    let mut request = request();
    request.input.push(Item::user(vec![Content::InputImage {
        image_url: "data:image/png;base64,cG5n".into(),
    }]));
    request.input.push(serde_json::from_value(json!({"type":"reasoning","id":"msg:0","summary":[],"encrypted_content":"anthropic-signature"})).unwrap());
    let steps = input(&request.input).unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(
        steps[1]["content"][0],
        json!({"type":"image","mime_type":"image/png","data":"cG5n"})
    );
}

/// An assistant message as another provider's turn left it in durable
/// history: a final answer whose only text is empty.
fn assistant(content: Value) -> Item {
    serde_json::from_value(json!({
        "type":"message","role":"assistant","id":"msg_1","phase":"final_answer",
        "content":content
    }))
    .unwrap()
}

/// Every text part in a request body, wherever it sits.
fn text_parts(body: &Value) -> Vec<&Value> {
    body["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|step| step["content"].as_array())
        .flatten()
        .filter(|part| part["type"] == "text")
        .collect()
}

#[test]
fn zero_length_text_is_not_replayed_and_an_emptied_message_is_dropped() {
    let mut request = request();
    request.input = vec![
        Item::user_text("Run the tool"),
        assistant(json!([{"type":"output_text","text":""}])),
        Item::user(vec![Content::input_text("")]),
        Item::user_text("Next task"),
    ];
    let sent = body(&request).unwrap();
    assert!(
        text_parts(&sent)
            .iter()
            .all(|part| part["text"].as_str().is_some_and(|text| !text.is_empty())),
        "{sent:#}"
    );
    let mut control = request.clone();
    control.input = vec![
        Item::user_text("Run the tool"),
        Item::user_text("Next task"),
    ];
    assert_eq!(sent, body(&control).unwrap());

    request.input[1] = assistant(json!([{"type":"output_text","text":" "}]));
    let steps = &body(&request).unwrap()["input"];
    assert_eq!(
        steps[1],
        json!({"type":"model_output","content":[{"type":"text","text":" "}]}),
        "whitespace is text and is kept"
    );
}

#[test]
fn mixed_parts_keep_their_order_without_zero_length_text() {
    let mut request = request();
    request.input = vec![
        Item::user(vec![
            Content::input_text(""),
            Content::InputImage {
                image_url: "data:image/png;base64,cG5n".into(),
            },
            Content::input_text("\n"),
            Content::input_text("Look"),
        ]),
        assistant(json!([
            {"type":"output_text","text":""},
            {"type":"output_text","text":"Done."},
            {"type":"output_text","text":""}
        ])),
    ];
    let steps = input(&request.input).unwrap();
    assert_eq!(
        steps,
        vec![
            json!({"type":"user_input","content":[
                {"type":"image","mime_type":"image/png","data":"cG5n"},
                {"type":"text","text":"\n"},
                {"type":"text","text":"Look"}
            ]}),
            json!({"type":"model_output","content":[{"type":"text","text":"Done."}]}),
        ]
    );
}

#[test]
fn an_empty_message_after_a_tool_step_leaves_tools_and_course_correction_intact() {
    let mut request = request();
    request.input = steered_history();
    let expected = body(&request).unwrap();
    // The same history with empty messages from another provider's turn
    // around the tool step and the steer.
    request
        .input
        .insert(2, assistant(json!([{"type":"output_text","text":""}])));
    request
        .input
        .insert(4, Item::user(vec![Content::input_text("")]));
    let sent = body(&request).unwrap();
    assert_eq!(sent, expected);
    let marked: Vec<&Value> = sent["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|step| noted(step))
        .collect();
    assert_eq!(marked.len(), 1, "{sent:#}");
    assert_eq!(marked[0]["content"][0]["text"], "Read b instead");
}

#[tokio::test]
async fn empty_messages_between_parallel_results_do_not_split_them_or_the_steer() {
    let (completion, _) = parse(&events(true)).await.unwrap();
    let empty_assistant = || assistant(json!([{"type":"output_text","text":""}]));
    let history = |empties: bool| {
        let mut items = vec![Item::user_text("Run the tool")];
        items.extend(completion.items.clone());
        items.push(Item::function_call_output("call_a", "one"));
        if empties {
            items.extend([empty_assistant(), Item::user(vec![Content::input_text("")])]);
        }
        items.push(Item::function_call_output("call_b", "two"));
        if empties {
            items.push(Item::user(vec![Content::input_text("")]));
        }
        items.push(Item::user_text("Read b instead"));
        items
    };
    let mut request = request();
    request.input = history(false);
    let expected = body(&request).unwrap();
    request.input = history(true);
    let sent = body(&request).unwrap();
    assert_eq!(sent, expected);
    let steps = sent["input"].as_array().unwrap();
    let results: Vec<&Value> = steps
        .iter()
        .filter(|step| step["type"] == "function_result")
        .collect();
    assert_eq!(
        results
            .iter()
            .map(|step| (
                step["call_id"].as_str().unwrap(),
                step["result"].as_str().unwrap()
            ))
            .collect::<Vec<_>>(),
        vec![("call_a", "one"), ("call_b", "two")],
        "{sent:#}"
    );
    assert!(noted(steps.last().unwrap()), "{sent:#}");

    // A turn another provider ended with an empty final answer is over: the
    // next message starts a turn and is not a course correction.
    let steer = request.input.pop().unwrap();
    request.input.extend([empty_assistant(), steer]);
    let sent = body(&request).unwrap();
    let steps = sent["input"].as_array().unwrap();
    assert_eq!(steps.len(), expected["input"].as_array().unwrap().len());
    assert_eq!(
        steps.last().unwrap()["content"][0]["text"],
        "Read b instead"
    );
    assert!(!noted(steps.last().unwrap()), "{sent:#}");
}

#[tokio::test]
async fn malformed_streams_never_complete() {
    let original = events(true);
    for malformed in [
        original
            .iter()
            .filter(|event| event["event_type"] != "interaction.created")
            .cloned()
            .collect::<Vec<_>>(),
        original
            .iter()
            .filter(|event| event["delta"]["type"] != "thought_signature")
            .cloned()
            .collect(),
        original
            .iter()
            .filter(|event| event["event_type"] != "step.stop")
            .cloned()
            .collect(),
        vec![json!({"event_type":"step.delta","index":0,"delta":{"type":"text","text":"orphan"}})],
        vec![
            json!({"event_type":"error","error":{"code":"invalid_argument","message":"invalid input"}}),
        ],
    ] {
        assert!(parse(&malformed).await.is_err());
    }
    let mut failed = original.clone();
    failed.last_mut().unwrap()["interaction"]["status"] = json!("failed");
    assert!(parse(&failed).await.is_err());
    let mut malformed = original.clone();
    malformed[6]["delta"]["arguments"] = json!("not json");
    assert!(parse(&malformed).await.is_err());
    let mut duplicate = original.clone();
    duplicate[9]["step"]["id"] = json!("call_a");
    assert!(parse(&duplicate).await.is_err());
    let mut mismatched = original;
    mismatched.last_mut().unwrap()["interaction"]["status"] = json!("completed");
    assert!(parse(&mismatched).await.is_err());
}

struct Server {
    endpoint: Endpoint,
    requests: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
    task: tokio::task::JoinHandle<()>,
}

type ServerState = (
    Arc<Mutex<Vec<(HeaderMap, Value)>>>,
    Arc<Mutex<std::vec::IntoIter<(StatusCode, String)>>>,
    Duration,
);

impl Server {
    async fn start(responses: Vec<(StatusCode, String)>) -> Self {
        Self::start_after(Duration::ZERO, responses).await
    }

    /// A server that holds back each response's headers for `delay`.
    async fn start_after(delay: Duration, responses: Vec<(StatusCode, String)>) -> Self {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let state = (
            requests.clone(),
            Arc::new(Mutex::new(responses.into_iter())),
            delay,
        );
        let router = Router::new()
            .route(
                "/v1beta/interactions",
                post(
                    |State((requests, replies, delay)): State<ServerState>,
                     headers: HeaderMap,
                     Json(body): Json<Value>| async move {
                        requests.lock().push((headers, body));
                        let (status, body) = replies.lock().next().unwrap();
                        tokio::time::sleep(delay).await;
                        Response::builder()
                            .status(status)
                            .header("Content-Type", "text/event-stream")
                            .body(Body::from_stream(futures_util::stream::iter(
                                body.into_bytes()
                                    .chunks(7)
                                    .map(|chunk| Ok::<_, std::io::Error>(chunk.to_vec()))
                                    .collect::<Vec<_>>(),
                            )))
                            .unwrap()
                    },
                ),
            )
            .with_state(state);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = Endpoint {
            base_url: format!("http://{}/v1beta", listener.local_addr().unwrap()),
            auth: AuthScheme::GoogApiKey,
            credential: Credential::Token("test-key".into()),
        };
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            endpoint,
            requests,
            task,
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn gemini_preview_is_one_bounded_low_effort_text_request() {
    let oversized = ": ignored keepalive frame\n\n".repeat(3_000);
    let server = Server::start(vec![
        (StatusCode::OK, sse(events(false))),
        (StatusCode::OK, sse(events(true))),
        (StatusCode::SERVICE_UNAVAILABLE, "private error body".into()),
        (StatusCode::OK, oversized + &sse(events(false))),
    ])
    .await;
    let client = InteractionsClient::new(server.endpoint.clone(), fast_retries()).unwrap();
    let preview = || client.preview_text("gemini-4-hydrogen", "Instructions", "Context".into());
    assert_eq!(preview().await.unwrap().as_deref(), Some("Réponse reçue"));
    assert!(preview().await.unwrap().is_none());
    let error = preview().await.unwrap_err().to_string();
    assert!(error.contains("503") && !error.contains("private"));
    assert!(
        preview()
            .await
            .unwrap_err()
            .to_string()
            .contains("stream budget")
    );
    let requests = server.requests.lock();
    assert_eq!(requests.len(), 4);
    let (headers, body) = &requests[0];
    assert_eq!(headers["x-goog-api-key"], "test-key");
    assert_eq!(headers["api-revision"], API_REVISION);
    assert!(headers.get("chatgpt-account-id").is_none());
    assert_eq!(body["tools"], json!([]));
    assert_eq!(body["store"], false);
    assert!(body.get("previous_interaction_id").is_none());
    assert_eq!(
        body["generation_config"],
        json!({"thinking_level":"low","thinking_summaries":"none","max_output_tokens":768})
    );
    assert_eq!(
        body["input"],
        json!([{"type":"user_input","content":[{"type":"text","text":"Context"}]}])
    );
}

fn sse(events: Vec<Value>) -> String {
    events
        .iter()
        .map(|event| {
            format!(
                "event: {}\r\ndata: {event}\r\n\r\n",
                event["event_type"].as_str().unwrap()
            )
        })
        .collect()
}

async fn run(client: &InteractionsClient, request: &Request) -> anyhow::Result<Completion> {
    let (sink, mut receiver) = mpsc::channel(100);
    let (result, ()) = tokio::join!(client.stream(request, sink), async {
        while receiver.recv().await.is_some() {}
    });
    result
}

#[tokio::test]
async fn transport_uses_native_route_revision_key_header_and_retries_partial_streams() {
    let partial = sse(events(false)[..6].to_vec());
    let server = Server::start(vec![
        (StatusCode::SERVICE_UNAVAILABLE, "unavailable".into()),
        (StatusCode::OK, partial),
        (StatusCode::OK, sse(events(false))),
    ])
    .await;
    let client = InteractionsClient::new(
        server.endpoint.clone(),
        RetryPolicy {
            attempts: 3,
            base_delay: Duration::ZERO,
            idle_timeout: Duration::from_secs(2),
            ..RetryPolicy::default()
        },
    )
    .unwrap();
    let completion = run(&client, &request()).await.unwrap();
    assert_eq!(completion.items.len(), 2);
    let requests = server.requests.lock();
    assert_eq!(requests.len(), 3);
    for (headers, body) in requests.iter() {
        assert_eq!(headers["x-goog-api-key"], "test-key");
        assert_eq!(headers["api-revision"], API_REVISION);
        assert!(!headers.contains_key("authorization"));
        assert_eq!(body["store"], false);
    }
}

#[tokio::test]
async fn headers_slower_than_the_idle_timeout_are_waited_for() {
    let server = Server::start_after(
        Duration::from_secs(2),
        vec![(StatusCode::OK, sse(events(false)))],
    )
    .await;
    let client = InteractionsClient::new(
        server.endpoint.clone(),
        RetryPolicy {
            attempts: 1,
            base_delay: Duration::ZERO,
            idle_timeout: Duration::from_secs(1),
            first_byte_timeout: Duration::from_secs(10),
            ..RetryPolicy::default()
        },
    )
    .unwrap();
    let completion = run(&client, &request()).await.unwrap();
    assert_eq!(completion.items.len(), 2);
    assert_eq!(server.requests.lock().len(), 1);
}

#[tokio::test]
async fn missing_headers_are_an_answered_retry_not_an_outage() {
    let server = Server::start_after(
        Duration::from_secs(3),
        vec![
            (StatusCode::OK, sse(events(false))),
            (StatusCode::OK, sse(events(false))),
        ],
    )
    .await;
    let client = InteractionsClient::new(
        server.endpoint.clone(),
        RetryPolicy {
            attempts: 2,
            base_delay: Duration::ZERO,
            first_byte_timeout: Duration::from_secs(1),
            ..RetryPolicy::default()
        },
    )
    .unwrap();
    let (completion, retries) = run_retries(&client, &request()).await;
    let error = format!("{:#}", completion.unwrap_err());
    assert!(error.contains("no response headers within"), "{error}");
    assert!(!error.contains("unreachable"), "{error}");
    assert_eq!(server.requests.lock().len(), 2);
    assert_eq!(retries.len(), 1);
    assert!(retries[0].unreachable_since.is_none());
}

#[tokio::test]
async fn a_stalled_error_body_is_bounded_by_the_idle_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint {
        base_url: format!("http://{}/v1beta", listener.local_addr().unwrap()),
        auth: AuthScheme::GoogApiKey,
        credential: Credential::Token("test-key".into()),
    };
    let server = tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 4096];
            let mut data = Vec::new();
            loop {
                let size = socket.read(&mut buffer).await.unwrap();
                data.extend_from_slice(&buffer[..size]);
                let Some(end) = data.windows(4).position(|part| part == b"\r\n\r\n") else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
                let length = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap();
                if data.len() >= end + 4 + length {
                    break;
                }
            }
            socket
                .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 100\r\n\r\n{")
                .await
                .unwrap();
            held.push(socket);
        }
    });
    let client = InteractionsClient::new(
        endpoint,
        RetryPolicy {
            attempts: 1,
            base_delay: Duration::ZERO,
            idle_timeout: Duration::from_secs(1),
            ..RetryPolicy::default()
        },
    )
    .unwrap();
    let error = tokio::time::timeout(Duration::from_secs(10), run(&client, &request()))
        .await
        .expect("a stalled error body must not hang the request")
        .unwrap_err();
    let error = format!("{error:#}");
    assert!(
        error.contains("HTTP 500 Internal Server Error body not received"),
        "{error}"
    );
    server.abort();
}

async fn start_keepalive_server(
    preamble: String,
    attempts: Arc<std::sync::atomic::AtomicUsize>,
) -> Endpoint {
    let app = Router::new().route(
        "/v1beta/interactions",
        post(move || {
            let preamble = preamble.clone();
            let attempts = attempts.clone();
            async move {
                attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let chunks = futures_util::stream::unfold(false, move |sent| {
                    let preamble = preamble.clone();
                    async move {
                        if !sent {
                            return Some((Ok::<_, std::io::Error>(preamble), true));
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        Some((Ok::<_, std::io::Error>(": keep-alive\n\n".to_owned()), true))
                    }
                });
                Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(chunks))
                    .unwrap()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Endpoint {
        base_url: format!("http://{address}/v1beta"),
        auth: AuthScheme::GoogApiKey,
        credential: Credential::Token("test-key".into()),
    }
}

async fn start_delayed_keepalive_server(
    preamble: String,
    keepalives: usize,
    interval: Duration,
    tail: String,
    attempts: Arc<std::sync::atomic::AtomicUsize>,
) -> Endpoint {
    let app = Router::new().route(
        "/v1beta/interactions",
        post(move || {
            let preamble = preamble.clone();
            let tail = tail.clone();
            let attempts = attempts.clone();
            async move {
                attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let chunks = futures_util::stream::unfold(0usize, move |step| {
                    let preamble = preamble.clone();
                    let tail = tail.clone();
                    async move {
                        if step == 0 {
                            return Some((Ok::<_, std::io::Error>(preamble), 1));
                        }
                        if step <= keepalives {
                            tokio::time::sleep(interval).await;
                            return Some((
                                Ok::<_, std::io::Error>(": keep-alive\n\n".to_owned()),
                                step + 1,
                            ));
                        }
                        if step == keepalives + 1 {
                            tokio::time::sleep(interval).await;
                            return Some((Ok::<_, std::io::Error>(tail), step + 1));
                        }
                        None
                    }
                });
                Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(chunks))
                    .unwrap()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Endpoint {
        base_url: format!("http://{address}/v1beta"),
        auth: AuthScheme::GoogApiKey,
        credential: Credential::Token("test-key".into()),
    }
}

#[tokio::test]
async fn mid_stream_gap_longer_than_every_timer_completes() {
    let stream = events(false);
    for (split, keepalives, interval) in [
        (2, 9, Duration::from_millis(25)),
        (6, 0, Duration::from_millis(200)),
    ] {
        let preamble = sse(stream[..split].to_vec());
        let tail = sse(stream[split..].to_vec());
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let endpoint =
            start_delayed_keepalive_server(preamble, keepalives, interval, tail, attempts.clone())
                .await;
        let client = InteractionsClient::new(
            endpoint,
            RetryPolicy {
                attempts: 2,
                base_delay: Duration::ZERO,
                first_event_timeout: Duration::from_millis(80),
                thinking_timeout: Duration::from_millis(40),
                idle_timeout: Duration::from_millis(40),
                ..RetryPolicy::default()
            },
        )
        .unwrap();
        let (result, retries) = run_retries(&client, &request()).await;
        let completion = result.unwrap();
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(retries.is_empty(), "{retries:?}");
        assert_eq!(completion.items.len(), 2);
        assert!(matches!(completion.items[0], Item::Reasoning(_)));
        assert_eq!(
            completion.items[1].assistant_text().as_deref(),
            Some("Réponse reçue")
        );
    }
}

#[tokio::test]
async fn missing_first_event_times_out_and_retries() {
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let stalled = sse(vec![
        json!({"event_type":"interaction.created","interaction":{"id":"int_wedged"}}),
        json!({"event_type":"interaction.status_update","status":"in_progress"}),
    ]);
    let ok = sse(events(false));
    let app = Router::new().route(
        "/v1beta/interactions",
        post({
            let attempts = attempts.clone();
            move || {
                let attempt = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let stalled = stalled.clone();
                let ok = ok.clone();
                async move {
                    if attempt == 0 {
                        let chunks = futures_util::stream::unfold(false, move |sent| {
                            let stalled = stalled.clone();
                            async move {
                                if !sent {
                                    return Some((Ok::<_, std::io::Error>(stalled), true));
                                }
                                std::future::pending::<()>().await;
                                None
                            }
                        });
                        Response::builder()
                            .header("content-type", "text/event-stream")
                            .body(Body::from_stream(chunks))
                            .unwrap()
                    } else {
                        Response::builder()
                            .header("content-type", "text/event-stream")
                            .body(Body::from(ok))
                            .unwrap()
                    }
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let endpoint = Endpoint {
        base_url: format!("http://{address}/v1beta"),
        auth: AuthScheme::GoogApiKey,
        credential: Credential::Token("test-key".into()),
    };
    let client = InteractionsClient::new(
        endpoint,
        RetryPolicy {
            attempts: 2,
            base_delay: Duration::ZERO,
            first_event_timeout: Duration::from_millis(80),
            ..RetryPolicy::default()
        },
    )
    .unwrap();
    let (result, retries) =
        tokio::time::timeout(Duration::from_secs(2), run_retries(&client, &request()))
            .await
            .expect("missing first event must time out and retry");
    let completion = result.unwrap();
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(retries.len(), 1);
    assert!(
        retries[0].reason.contains("first stream event"),
        "{}",
        retries[0].reason
    );
    assert_eq!(completion.items.len(), 2);
}

#[tokio::test]
async fn a_started_stream_that_goes_silent_ends_after_the_longest_silence() {
    let status = sse(vec![
        json!({"event_type":"interaction.status_update","status":"in_progress"}),
    ]);
    for filler in [None, Some(": keep-alive\n\n".to_owned()), Some(status)] {
        let started = sse(events(false)[..3].to_vec());
        let app = Router::new().route(
            "/v1beta/interactions",
            post(move || {
                let started = started.clone();
                let filler = filler.clone();
                async move {
                    let chunks = futures_util::stream::unfold(false, move |sent| {
                        let started = started.clone();
                        let filler = filler.clone();
                        async move {
                            if !sent {
                                return Some((Ok::<_, std::io::Error>(started), true));
                            }
                            let Some(filler) = filler else {
                                std::future::pending::<()>().await;
                                return None;
                            };
                            tokio::time::sleep(Duration::from_millis(10)).await;
                            Some((Ok(filler), true))
                        }
                    });
                    Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(Body::from_stream(chunks))
                        .unwrap()
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let endpoint = Endpoint {
            base_url: format!("http://{address}/v1beta"),
            auth: AuthScheme::GoogApiKey,
            credential: Credential::Token("test-key".into()),
        };
        let client = InteractionsClient::new(
            endpoint,
            RetryPolicy {
                attempts: 1,
                base_delay: Duration::ZERO,
                first_byte_timeout: Duration::from_millis(150),
                first_event_timeout: Duration::from_millis(40),
                thinking_timeout: Duration::from_millis(40),
                idle_timeout: Duration::from_millis(40),
                ..RetryPolicy::default()
            },
        )
        .unwrap();
        let started = std::time::Instant::now();
        let (result, _) =
            tokio::time::timeout(Duration::from_secs(5), run_retries(&client, &request()))
                .await
                .expect("a stalled stream must end, whatever fills its silence");
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("Gemini stream idle"), "{error}");
        assert!(started.elapsed() >= Duration::from_millis(150));
    }
}

#[tokio::test]
async fn keepalive_only_stream_hits_first_event_timeout() {
    let cases = [
        vec![],
        vec![
            json!({"event_type":"interaction.created","interaction":{"id":"int_wedged"}}),
            json!({"event_type":"interaction.status_update","status":"in_progress"}),
        ],
        vec![
            json!({"event_type":"interaction.created","interaction":{"id":"int_queued"}}),
            json!({"event_type":"interaction.status_update","status":"queued"}),
        ],
    ];
    for preamble in cases {
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let endpoint = start_keepalive_server(sse(preamble), attempts.clone()).await;
        let client = InteractionsClient::new(
            endpoint,
            RetryPolicy {
                attempts: 2,
                base_delay: Duration::ZERO,
                first_event_timeout: Duration::from_millis(80),
                ..RetryPolicy::default()
            },
        )
        .unwrap();
        let (result, retries) =
            tokio::time::timeout(Duration::from_secs(2), run_retries(&client, &request()))
                .await
                .expect("keepalives must not defeat first-event timeout");
        let error = format!("{:#}", result.unwrap_err());
        assert!(
            error.contains("Gemini stream") && error.contains("first stream event"),
            "{error}"
        );
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(retries.len(), 1);
    }
}

#[tokio::test]
async fn unknown_status_update_before_step_start_preserves_first_event_timeout() {
    let stream = events(false);
    let preamble = sse(vec![
        stream[0].clone(),
        json!({"event_type":"interaction.status_update","status":"queued"}),
    ]);
    let tail = sse(stream[1..].to_vec());
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let endpoint = start_delayed_keepalive_server(
        preamble,
        9,
        Duration::from_millis(20),
        tail,
        attempts.clone(),
    )
    .await;
    let client = InteractionsClient::new(
        endpoint,
        RetryPolicy {
            attempts: 2,
            base_delay: Duration::ZERO,
            first_event_timeout: Duration::from_millis(600),
            idle_timeout: Duration::from_millis(80),
            ..RetryPolicy::default()
        },
    )
    .unwrap();
    let (result, retries) = run_retries(&client, &request()).await;
    let completion = result.unwrap();
    assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(retries.is_empty(), "{retries:?}");
    assert_eq!(
        completion.items[1].assistant_text().as_deref(),
        Some("Réponse reçue")
    );
}

async fn run_retries(
    client: &InteractionsClient,
    request: &Request,
) -> (anyhow::Result<Completion>, Vec<Retry>) {
    let (sink, mut receiver) = mpsc::channel(100);
    let (result, retries) = tokio::join!(client.stream(request, sink), async {
        let mut retries = Vec::new();
        while let Some(event) = receiver.recv().await {
            if let StreamEvent::Retry {
                retry: Some(retry),
                discard,
            } = event
            {
                assert!(discard, "a retried attempt's output is discarded");
                retries.push(retry);
            }
        }
        retries
    });
    (result, retries)
}

fn fast_retries() -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        base_delay: Duration::ZERO,
        idle_timeout: Duration::from_secs(2),
        ..RetryPolicy::default()
    }
}

#[tokio::test]
async fn mid_stream_resource_exhausted_is_retried_as_a_rate_limit() {
    let mut limited = events(false)[..6].to_vec();
    limited.push(json!({"event_type":"error","error":{"message":"Resource exhausted. Please try again later.","code":"too_many_requests"}}));
    let server = Server::start(vec![
        (StatusCode::OK, sse(limited.clone())),
        (StatusCode::OK, sse(events(false))),
    ])
    .await;
    let client = InteractionsClient::new(server.endpoint.clone(), fast_retries()).unwrap();
    let (completion, retries) = run_retries(&client, &request()).await;
    assert_eq!(completion.unwrap().items.len(), 2);
    assert_eq!(server.requests.lock().len(), 2);
    assert_eq!(retries.len(), 1);
    assert!(retries[0].rate_limited_since.is_some());
    assert!(
        retries[0].reason.starts_with("rate limited, retrying in"),
        "{}",
        retries[0].reason
    );

    let server = Server::start(vec![(StatusCode::OK, sse(limited))]).await;
    let client = InteractionsClient::new(
        server.endpoint.clone(),
        RetryPolicy {
            rate_limit_window: Duration::ZERO,
            ..fast_retries()
        },
    )
    .unwrap();
    let error = run(&client, &request()).await.unwrap_err().to_string();
    assert!(
        error.contains("Resource exhausted")
            && error.contains("rate limited for 0m00s, 1 attempts"),
        "{error}"
    );
}

fn failing_stream(error: Value) -> (StatusCode, String) {
    let mut events = events(true)[..7].to_vec();
    events.push(json!({"event_type":"error","error":error}));
    (StatusCode::OK, sse(events))
}

fn retries(attempts: u32) -> RetryPolicy {
    RetryPolicy {
        attempts,
        ..fast_retries()
    }
}

const MALFORMED: &str = "Model generated invalid JSON syntax and the output could not be parsed. Please retry the request.";

#[tokio::test]
async fn mid_stream_malformed_function_call_is_retried_with_the_error_in_the_prompt() {
    let server = Server::start(vec![
        failing_stream(json!({"message":MALFORMED,"code":"malformed_function_call"})),
        (StatusCode::SERVICE_UNAVAILABLE, "unavailable".into()),
        (StatusCode::OK, sse(events(true))),
    ])
    .await;
    let client = InteractionsClient::new(server.endpoint.clone(), retries(4)).unwrap();
    let (completion, retries) = run_retries(&client, &request()).await;
    assert_eq!(completion.unwrap().items.len(), 3);
    assert_eq!(retries.len(), 2);
    assert_eq!(retries[0].max_attempts, 4);
    // The 503 before any answer is an outage, waited out apart from the
    // attempt budget.
    assert!(retries[1].unreachable_since.is_some());
    let requests = server.requests.lock();
    let first = requests[0].1["input"].as_array().unwrap();
    for (_, body) in &requests[1..] {
        let retried = body["input"].as_array().unwrap();
        assert_eq!(retried[..first.len()], first[..]);
        let [note] = &retried[first.len()..] else {
            panic!("each retry adds one step: {retried:?}");
        };
        assert_eq!(note["type"], "user_input");
        assert!(note.to_string().contains(MALFORMED), "{note}");
    }
}

/// The note about the failed attempt can take a request that just fit over the
/// size limit: that retry is not sent.
#[tokio::test]
async fn a_retry_whose_error_note_is_over_the_size_limit_is_not_sent() {
    let server = Server::start(vec![
        failing_stream(json!({"message":MALFORMED,"code":"malformed_function_call"})),
        (StatusCode::OK, sse(events(true))),
    ])
    .await;
    let limit = body(&request()).unwrap().to_string().len() as u64;
    let client = InteractionsClient::new(server.endpoint.clone(), retries(4))
        .unwrap()
        .with_dialect(crate::Dialect {
            max_request_bytes: Some(limit),
            ..crate::Dialect::default()
        });
    let (completion, _) = run_retries(&client, &request()).await;
    let error = completion.unwrap_err();
    assert!(
        matches!(
            error.downcast_ref(),
            Some(crate::responses::RequestError::OverSizeLimit { size, .. }) if *size > limit
        ),
        "{error:#}"
    );
    assert_eq!(server.requests.lock().len(), 1);
}

#[tokio::test]
async fn mid_stream_malformed_response_is_retried_with_the_error_in_the_prompt() {
    const UNPARSED: &str =
        "Model generated a malformed response that could not be parsed. Please retry the request.";
    let server = Server::start(vec![
        failing_stream(json!({"message":UNPARSED,"code":"malformed_response"})),
        (StatusCode::OK, sse(events(true))),
    ])
    .await;
    let client = InteractionsClient::new(server.endpoint.clone(), retries(4)).unwrap();
    let (completion, retries) = run_retries(&client, &request()).await;
    assert_eq!(completion.unwrap().items.len(), 3);
    let [retry] = &retries[..] else {
        panic!("one retry: {retries:?}");
    };
    assert_eq!((retry.attempt, retry.max_attempts), (2, 4));
    let requests = server.requests.lock();
    let first = requests[0].1["input"].as_array().unwrap();
    let retried = requests[1].1["input"].as_array().unwrap();
    assert_eq!(retried[..first.len()], first[..]);
    let [note] = &retried[first.len()..] else {
        panic!("the retry adds one step: {retried:?}");
    };
    assert_eq!(note["type"], "user_input");
    assert!(note.to_string().contains(UNPARSED), "{note}");
}

#[tokio::test]
async fn mid_stream_unavailable_and_deadline_exceeded_are_retried_as_transient() {
    let server = Server::start(vec![
        failing_stream(
            json!({"message":"Deadline expired before operation could complete.","code":"deadline_exceeded"}),
        ),
        failing_stream(
            json!({"message":"The service is currently unavailable.","code":503,"status":"UNAVAILABLE"}),
        ),
        (StatusCode::OK, sse(events(false))),
    ])
    .await;
    let client = InteractionsClient::new(server.endpoint.clone(), retries(4)).unwrap();
    let (completion, retries) = run_retries(&client, &request()).await;
    assert_eq!(completion.unwrap().items.len(), 2);
    assert_eq!(retries.len(), 2);
    assert!(
        retries
            .iter()
            .all(|retry| retry.max_attempts == 4 && retry.rate_limited_since.is_none())
    );
    let requests = server.requests.lock();
    assert!(requests.iter().all(|(_, body)| body == &requests[0].1));
}

#[tokio::test]
async fn malformed_function_calls_fail_the_turn_after_the_retry_budget() {
    let malformed = json!({"message":MALFORMED,"code":"malformed_function_call"});
    let server = Server::start(vec![failing_stream(malformed); 3]).await;
    let client = InteractionsClient::new(server.endpoint.clone(), retries(3)).unwrap();
    let error = run(&client, &request()).await.unwrap_err().to_string();
    assert!(
        error.contains("malformed_function_call") && error.contains("after 3 attempts"),
        "{error}"
    );
    assert_eq!(server.requests.lock().len(), 3);
}

fn failed_interaction() -> (StatusCode, String) {
    let mut events = events(false)[..7].to_vec();
    events.push(json!({"event_type":"interaction.completed","interaction":{"id":"interaction_1","status":"failed"}}));
    (StatusCode::OK, sse(events))
}

#[tokio::test]
async fn failed_interaction_is_retried_and_the_turn_completes() {
    let server = Server::start(vec![
        failed_interaction(),
        (StatusCode::OK, sse(events(false))),
    ])
    .await;
    let client = InteractionsClient::new(server.endpoint.clone(), retries(4)).unwrap();
    let (completion, retries) = run_retries(&client, &request()).await;
    assert_eq!(completion.unwrap().items.len(), 2);
    let [retry] = &retries[..] else {
        panic!("one retry: {retries:?}");
    };
    assert_eq!((retry.attempt, retry.max_attempts), (2, 4));
    assert!(
        retry.reason.contains("interaction failed"),
        "{}",
        retry.reason
    );
    let requests = server.requests.lock();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].1, requests[0].1);
}

#[tokio::test]
async fn failed_status_update_is_retried() {
    let mut failed = events(false)[..3].to_vec();
    failed.push(json!({"event_type":"interaction.status_update","status":"failed"}));
    let server = Server::start(vec![
        (StatusCode::OK, sse(failed)),
        (StatusCode::OK, sse(events(false))),
    ])
    .await;
    let client = InteractionsClient::new(server.endpoint.clone(), retries(4)).unwrap();
    let (completion, retries) = run_retries(&client, &request()).await;
    assert_eq!(completion.unwrap().items.len(), 2);
    assert_eq!(retries.len(), 1);
}

#[tokio::test]
async fn interaction_failed_carries_provider_error_details() {
    let mut completed_failed = events(false)[..7].to_vec();
    completed_failed.push(json!({
        "event_type": "interaction.completed",
        "interaction": {
            "id": "interaction_1",
            "status": "failed",
            "errors": [{"code": "internal", "message": "backend exploded"}]
        }
    }));
    let error = format!("{:#}", parse(&completed_failed).await.unwrap_err());
    assert!(
        error.contains("interaction failed") && error.contains("backend exploded"),
        "{error}"
    );

    let mut status_failed = events(false)[..3].to_vec();
    status_failed.push(json!({
        "event_type": "interaction.status_update",
        "status": "failed",
        "error": {"code": "deadline_exceeded", "message": "20m limit reached"}
    }));
    let error = format!("{:#}", parse(&status_failed).await.unwrap_err());
    assert!(
        error.contains("interaction failed") && error.contains("20m limit reached"),
        "{error}"
    );
}

#[tokio::test]
async fn failed_interactions_fail_the_turn_after_the_retry_budget() {
    let server = Server::start(vec![failed_interaction(); 4]).await;
    let client = InteractionsClient::new(server.endpoint.clone(), retries(4)).unwrap();
    let (completion, retries) = run_retries(&client, &request()).await;
    let error = completion.unwrap_err().to_string();
    assert!(
        error.contains("interaction failed") && error.contains("after 4 attempts"),
        "{error}"
    );
    assert_eq!(retries.len(), 3);
    assert_eq!(server.requests.lock().len(), 4);
}

#[tokio::test]
async fn cancelled_interaction_stays_terminal() {
    let mut events = events(false)[..3].to_vec();
    events.push(json!({"event_type":"interaction.status_update","status":"cancelled"}));
    let server = Server::start(vec![(StatusCode::OK, sse(events))]).await;
    let client = InteractionsClient::new(server.endpoint.clone(), retries(4)).unwrap();
    let (completion, retries) = run_retries(&client, &request()).await;
    assert!(completion.unwrap_err().to_string().contains("cancelled"));
    assert!(retries.is_empty());
    assert_eq!(server.requests.lock().len(), 1);
}

#[tokio::test]
async fn mid_stream_refusals_stay_terminal() {
    for error in [
        json!({"message":"Safety violations blocked the request.","code":"safety"}),
        json!({"message":"invalid input","code":"invalid_request"}),
        json!({"message":"daily quota","code":"quota_exceeded"}),
    ] {
        let server = Server::start(vec![failing_stream(error.clone())]).await;
        let client = InteractionsClient::new(server.endpoint.clone(), retries(4)).unwrap();
        let (completion, retries) = run_retries(&client, &request()).await;
        let message = completion.unwrap_err().to_string();
        assert!(
            message.contains(error["code"].as_str().unwrap()),
            "{message}"
        );
        assert!(retries.is_empty(), "{error}");
        assert_eq!(server.requests.lock().len(), 1);
    }
}

/// Gemini refuses a request over the model's input limit as an ordinary
/// invalid request, streamed or as an HTTP 400. Either is a context limit,
/// so the coordinator compacts instead of failing on the same history.
#[tokio::test]
async fn input_over_the_token_limit_is_a_context_limit() {
    let message = "The input token count exceeds the maximum number of tokens allowed (1048576); input token count: 1069757.";
    let http = json!({"error":{"code":400,"message":"The input token count (1069757) exceeds the maximum number of tokens allowed (1048576).","status":"INVALID_ARGUMENT"}});
    for response in [
        failing_stream(json!({"message":message,"code":"invalid_request"})),
        (StatusCode::BAD_REQUEST, http.to_string()),
    ] {
        let server = Server::start(vec![response]).await;
        let client = InteractionsClient::new(server.endpoint.clone(), retries(4)).unwrap();
        let (completion, retries) = run_retries(&client, &request()).await;
        let error = completion.unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<crate::responses::RequestError>(),
                Some(crate::responses::RequestError::ContextLimit(_))
            ),
            "{error:#}"
        );
        assert!(retries.is_empty());
        assert_eq!(server.requests.lock().len(), 1);
    }
}

#[tokio::test]
async fn request_time_429_waits_out_gemini_retry_delay() {
    let limited = json!({"error":{"code":429,"message":"Resource exhausted.","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"0.2s"}]}});
    let server = Server::start(vec![
        (StatusCode::TOO_MANY_REQUESTS, limited.to_string()),
        (StatusCode::OK, sse(events(false))),
    ])
    .await;
    let client = InteractionsClient::new(server.endpoint.clone(), fast_retries()).unwrap();
    let (completion, retries) = run_retries(&client, &request()).await;
    assert_eq!(completion.unwrap().items.len(), 2);
    assert_eq!(server.requests.lock().len(), 2);
    assert_eq!(retries.len(), 1);
    assert!(retries[0].rate_limited_since.is_some());
    assert!(
        retries[0].delay >= Duration::from_millis(200),
        "{:?}",
        retries[0].delay
    );
}

#[tokio::test]
async fn bearer_auth_and_terminal_http_errors_are_not_retried() {
    let server = Server::start(vec![(StatusCode::BAD_REQUEST, "invalid model".into())]).await;
    let mut endpoint = server.endpoint.clone();
    endpoint.auth = AuthScheme::Bearer;
    let client = InteractionsClient::new(endpoint, RetryPolicy::default()).unwrap();
    let error = run(&client, &request()).await.unwrap_err();
    assert!(error.to_string().contains("400"));
    let requests = server.requests.lock();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0["authorization"], "Bearer test-key");
    assert!(!requests[0].0.contains_key("x-goog-api-key"));
}

#[tokio::test]
async fn dropping_a_live_request_closes_the_http_stream() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = Endpoint { base_url:format!("http://{}/v1beta",listener.local_addr().unwrap()), auth:AuthScheme::Bearer, credential:Credential::None };
        let (started, ready) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 4096];
            let mut data = Vec::new();
            loop {
                let size = socket.read(&mut buffer).await.unwrap();
                assert_ne!(size, 0);
                data.extend_from_slice(&buffer[..size]);
                if let Some(end) = data.windows(4).position(|part| part == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&data[..end]);
                    let length = headers.lines().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length: ").and_then(|value| value.parse::<usize>().ok())).unwrap();
                    if data.len() >= end + 4 + length { break; }
                }
            }
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap();
            started.send(()).unwrap();
            match socket.read(&mut buffer).await {
                Ok(size) => assert_eq!(size, 0),
                Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset),
            }
        });
        let client = InteractionsClient::new(endpoint, RetryPolicy::default()).unwrap();
        let request = request();
        let task = tokio::spawn(async move { run(&client, &request).await });
        ready.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        server.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn native_steps_keep_annotations_and_signature_only_thoughts_after_restore() {
    let mut stream = events(false);
    stream[1]["step"]["signature"] = json!("initial-signature");
    stream.retain(|event| event["delta"]["type"] != "thought_summary");
    let annotations =
        json!([{"type":"url_citation","url":"https://example.com","start_index":0,"end_index":8}]);
    for event in &mut stream {
        if event["delta"]["text"] == "Réponse " {
            event["delta"]["annotations"] = annotations.clone();
        }
    }
    let (completion, _) = parse(&stream).await.unwrap();
    let saved = serde_json::to_string(&completion.items).unwrap();
    let restored: Vec<Item> = serde_json::from_str(&saved).unwrap();
    let steps = input(&restored).unwrap();
    assert_eq!(
        steps[0],
        json!({"type":"thought","summary":[],"signature":"opaque-signature"})
    );
    assert_eq!(steps[1]["content"][0]["annotations"], annotations);
    assert_eq!(
        input(&compaction::clear_tools(&restored, 0)).unwrap(),
        steps
    );
    assert!(compaction::trim(&restored).iter().all(|item| match item {
        Item::Message(message) => message.native_step.is_none(),
        _ => true,
    }));
}

#[tokio::test]
async fn annotation_and_unknown_deltas_keep_the_reply() {
    struct Warnings(Arc<Mutex<Vec<String>>>);
    struct Fields(String);
    impl tracing::field::Visit for Fields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push_str(&format!("{}={value:?} ", field.name()));
        }
    }
    impl tracing::Subscriber for Warnings {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() == tracing::Level::WARN
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            self.0.lock().push(fields.0);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }
    let annotations =
        json!([{"type":"url_citation","url":"https://example.com","start_index":0,"end_index":7}]);
    let mut stream = events(false);
    let stop = stream
        .iter()
        .position(|event| event["event_type"] == "step.stop" && event["index"] == 1)
        .unwrap();
    stream.splice(
        stop..stop,
        [
            json!({"event_type":"step.delta","index":1,"delta":{"type":"text_annotation_delta","annotations":annotations}}),
            json!({"event_type":"step.delta","index":1,"delta":{"type":"future_delta","payload":{}}}),
        ],
    );
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let parsed = {
        let _logging = tracing::subscriber::set_default(Warnings(warnings.clone()));
        parse(&stream).await
    };
    let (completion, _) = parsed.unwrap();
    assert_eq!(
        completion.items[1].assistant_text().as_deref(),
        Some("Réponse reçue")
    );
    let steps = input(&completion.items).unwrap();
    assert_eq!(steps[1]["content"][0]["annotations"], annotations);
    let warnings = warnings.lock();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("future_delta"), "{warnings:?}");
    assert!(warnings[0].contains("model_output"), "{warnings:?}");
}

/// A function call's arguments come only in `arguments_delta`: an unknown
/// delta inside a call ends the turn, so the call never runs with part of
/// its arguments; outside a call, it is only skipped.
#[tokio::test]
async fn an_unknown_delta_in_a_function_call_ends_the_turn() {
    let mut stream = events(true);
    let first_argument = stream
        .iter()
        .position(|event| event["delta"]["type"] == "arguments_delta" && event["index"] == 1)
        .unwrap();
    stream.insert(
        first_argument + 1,
        json!({"event_type":"step.delta","index":1,"delta":{"type":"future_arguments_delta","arguments":"\"x\""}}),
    );
    let error = parse(&stream).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("future_arguments_delta"),
        "{error:#}"
    );
}

#[tokio::test]
async fn incomplete_inside_thought_drops_unsigned_block_and_marks_truncated() {
    for with_stop in [true, false] {
        let mut stream = vec![
            json!({"event_type":"interaction.created","interaction":{"id":"interaction_1","status":"in_progress"}}),
            json!({"event_type":"step.start","index":0,"step":{"type":"thought"}}),
            json!({"event_type":"step.delta","index":0,"delta":{"type":"thought_summary","content":{"type":"text","text":"Thinking deeply..."}}}),
        ];
        if with_stop {
            stream.push(json!({"event_type":"step.stop","index":0}));
        }
        stream.push(json!({
            "event_type":"interaction.completed",
            "interaction":{
                "id":"interaction_1",
                "status":"incomplete",
                "usage":{"total_input_tokens":5000,"total_cached_tokens":4096,"total_output_tokens":0,"total_thought_tokens":65536,"total_tokens":70536}
            }
        }));
        let (completion, received) = parse(&stream).await.unwrap();
        assert!(completion.truncated, "with_stop={with_stop}");
        assert!(
            completion.items.is_empty(),
            "with_stop={with_stop}: {:?}",
            completion.items
        );
        assert_eq!(completion.usage.reasoning_output_tokens, 65_536);
        assert_eq!(completion.usage.output_tokens, 65_536);
        assert!(
            received
                .iter()
                .any(|event| matches!(event, StreamEvent::ItemDone(Item::Reasoning(_)))),
            "with_stop={with_stop}"
        );
    }
}

#[tokio::test]
async fn incomplete_mid_text_keeps_signed_thought_partial_text_and_drops_empty_output() {
    for with_stop in [true, false] {
        let mut stream = vec![
            json!({"event_type":"interaction.created","interaction":{"id":"interaction_1","status":"in_progress"}}),
            json!({"event_type":"step.start","index":0,"step":{"type":"thought"}}),
            json!({"event_type":"step.delta","index":0,"delta":{"type":"thought_signature","signature":"opaque-signature"}}),
            json!({"event_type":"step.stop","index":0}),
            json!({"event_type":"step.start","index":1,"step":{"type":"model_output"}}),
            json!({"event_type":"step.delta","index":1,"delta":{"type":"text","text":"Partial answer"}}),
        ];
        if with_stop {
            stream.push(json!({"event_type":"step.stop","index":1}));
        }
        stream.push(json!({
            "event_type":"interaction.completed",
            "interaction":{"id":"interaction_1","status":"incomplete","usage":{"total_input_tokens":100,"total_output_tokens":65000,"total_thought_tokens":536,"total_tokens":65636}}
        }));
        let (completion, _) = parse(&stream).await.unwrap();
        assert!(completion.truncated);
        assert_eq!(completion.items.len(), 2);
        assert_eq!(
            completion.items[1].assistant_text().as_deref(),
            Some("Partial answer")
        );
        let mut next = request();
        next.input.extend(completion.items);
        next.input
            .push(Item::developer_breakpoint_text("Continue from above."));
        let steps = body(&next).unwrap()["input"].clone();
        assert_eq!(steps[1]["type"], "thought");
        assert_eq!(steps[1]["signature"], "opaque-signature");
        assert_eq!(steps[2]["type"], "model_output");
        assert_eq!(steps[2]["content"][0]["text"], "Partial answer");
        assert_eq!(steps[3]["type"], "user_input");
    }

    // Cut off right after model_output starts, before any text delta arrives.
    let empty_output = vec![
        json!({"event_type":"interaction.created","interaction":{"id":"interaction_1","status":"in_progress"}}),
        json!({"event_type":"step.start","index":0,"step":{"type":"thought"}}),
        json!({"event_type":"step.delta","index":0,"delta":{"type":"thought_signature","signature":"opaque-signature"}}),
        json!({"event_type":"step.stop","index":0}),
        json!({"event_type":"step.start","index":1,"step":{"type":"model_output"}}),
        json!({"event_type":"interaction.completed","interaction":{"id":"interaction_1","status":"incomplete","usage":{"total_input_tokens":100,"total_output_tokens":0,"total_thought_tokens":65536,"total_tokens":65636}}}),
    ];
    let (completion, _) = parse(&empty_output).await.unwrap();
    assert!(completion.truncated);
    assert_eq!(completion.items.len(), 1);
    assert!(matches!(&completion.items[0], Item::Reasoning(_)));
}

#[tokio::test]
async fn incomplete_function_calls_leave_cut_off_or_empty_final_call_unrunnable() {
    // Completed call_a + cut-off JSON call_b carrying a function signature.
    let mut stream = vec![
        json!({"event_type":"interaction.created","interaction":{"id":"interaction_1","status":"in_progress"}}),
        json!({"event_type":"step.start","index":0,"step":{"type":"thought"}}),
        json!({"event_type":"step.delta","index":0,"delta":{"type":"thought_signature","signature":"opaque-signature"}}),
        json!({"event_type":"step.stop","index":0}),
        json!({"event_type":"step.start","index":1,"step":{"type":"function_call","id":"call_a","name":"read_file","arguments":{}}}),
        json!({"event_type":"step.delta","index":1,"delta":{"type":"arguments_delta","arguments":"{\"path\":\"one\"}"}}),
        json!({"event_type":"step.stop","index":1}),
        json!({"event_type":"step.start","index":2,"step":{"type":"function_call","id":"call_b","name":"read_file","arguments":{},"signature":"fn-sig"}}),
        json!({"event_type":"step.delta","index":2,"delta":{"type":"arguments_delta","arguments":"{\"path\":\"tw"}}),
        json!({"event_type":"interaction.completed","interaction":{"id":"interaction_1","status":"incomplete","usage":{"total_input_tokens":100,"total_output_tokens":65536,"total_thought_tokens":0,"total_tokens":65636}}}),
    ];
    let (mut completion, _) = parse(&stream).await.unwrap();
    assert!(completion.truncated);
    let Item::FunctionCall(call_a) = &completion.items[1] else {
        panic!("expected call_a");
    };
    assert_eq!(call_a.arguments, "{\"path\":\"one\"}");
    let Item::FunctionCall(call_b) = &mut completion.items[2] else {
        panic!("expected call_b");
    };
    assert!(
        serde_json::from_str::<Value>(&call_b.arguments).is_err(),
        "cut-off call must be unparseable so coordinator skips execution"
    );
    // Coordinator rewrites cut-off call arguments to "{}" before replaying.
    call_b.arguments = "{}".into();
    let replayed = input(&completion.items).unwrap();
    assert_eq!(replayed[2]["arguments"], json!({}));
    assert_eq!(replayed[2]["signature"], "fn-sig");

    // Completed zero-arg call_a followed by final call_b cut off before its first delta.
    stream.truncate(4);
    stream.extend([
        json!({"event_type":"step.start","index":1,"step":{"type":"function_call","id":"call_a","name":"compact","arguments":{}}}),
        json!({"event_type":"step.stop","index":1}),
        json!({"event_type":"step.start","index":2,"step":{"type":"function_call","id":"call_b","name":"merge_pr","arguments":{}}}),
        json!({"event_type":"step.stop","index":2}),
        json!({"event_type":"interaction.completed","interaction":{"id":"interaction_1","status":"incomplete","usage":{"total_input_tokens":100,"total_output_tokens":65536,"total_thought_tokens":0,"total_tokens":65636}}}),
    ]);
    let (completion, _) = parse(&stream).await.unwrap();
    assert!(completion.truncated);
    let Item::FunctionCall(call_a) = &completion.items[1] else {
        panic!("expected call_a");
    };
    assert_eq!(call_a.arguments, "{}");
    let Item::FunctionCall(call_b) = &completion.items[2] else {
        panic!("expected call_b");
    };
    assert!(call_b.arguments.is_empty());

    // A completed zero-arg call followed by a trailing unsigned thought or empty
    // output remains runnable after the trailing step is pruned.
    for trailing in [
        json!({"event_type":"step.start","index":2,"step":{"type":"thought"}}),
        json!({"event_type":"step.start","index":2,"step":{"type":"model_output"}}),
    ] {
        stream.truncate(4);
        stream.extend([
            json!({"event_type":"step.start","index":1,"step":{"type":"function_call","id":"call_a","name":"compact","arguments":{}}}),
            json!({"event_type":"step.stop","index":1}),
            trailing,
            json!({"event_type":"interaction.completed","interaction":{"id":"interaction_1","status":"incomplete","usage":{"total_input_tokens":100,"total_output_tokens":65536,"total_thought_tokens":0,"total_tokens":65636}}}),
        ]);
        let (completion, _) = parse(&stream).await.unwrap();
        assert!(completion.truncated);
        assert_eq!(completion.items.len(), 2);
        let Item::FunctionCall(call_a) = &completion.items[1] else {
            panic!("expected call_a");
        };
        assert_eq!(call_a.arguments, "{}");
    }
}

#[tokio::test]
async fn completed_streams_still_reject_unsigned_thoughts_and_non_object_call_arguments() {
    let mut unsigned_completed = events(false);
    unsigned_completed.retain(|event| event["delta"]["type"] != "thought_signature");
    let err = parse(&unsigned_completed).await.unwrap_err();
    assert!(
        err.to_string()
            .contains("thought completed without a signature")
    );

    let mut non_object_args = events(true);
    non_object_args[6]["delta"]["arguments"] = json!("[1,2]");
    non_object_args.remove(7);
    let err = parse(&non_object_args).await.unwrap_err();
    assert!(
        err.to_string()
            .contains("function arguments must be an object")
    );
}

#[test]
fn oversized_images_are_resized_and_unreadable_ones_become_notes() {
    use std::io::Cursor;

    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{DynamicImage, ImageFormat, Rgb, RgbImage, Rgba};

    let encode = |img: &DynamicImage, fmt: ImageFormat, mime: &str| {
        let mut bytes = Cursor::new(Vec::new());
        img.write_to(&mut bytes, fmt).unwrap();
        format!("data:{mime};base64,{}", STANDARD.encode(bytes.into_inner()))
    };

    let mut seed = 7_u32;
    let photo = RgbImage::from_fn(2400, 120, |x, y| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        Rgb([(x / 8) as u8, (y / 2) as u8, (seed % 48) as u8])
    });
    let opaque_png = encode(
        &DynamicImage::ImageRgba8(DynamicImage::ImageRgb8(photo.clone()).to_rgba8()),
        ImageFormat::Png,
        "image/png",
    );
    let mut transparent = DynamicImage::ImageRgb8(photo).to_rgba8();
    transparent.put_pixel(3, 3, Rgba([0, 0, 0, 0]));
    let transparent_png = encode(
        &DynamicImage::ImageRgba8(transparent),
        ImageFormat::Png,
        "image/png",
    );
    let small_png = encode(
        &DynamicImage::ImageRgb8(RgbImage::from_pixel(20, 10, Rgb([10, 20, 30]))),
        ImageFormat::Png,
        "image/png",
    );

    let heic_bytes = b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00mif1heic";
    let heic_data = STANDARD.encode(heic_bytes);
    let heif_bytes = b"\x00\x00\x00\x18ftypmif1\x00\x00\x00\x00mif1heic";
    let heif_data = STANDARD.encode(heif_bytes);

    let mut req = request();
    req.input = vec![Item::user(vec![
        Content::InputImage {
            image_url: opaque_png,
        },
        Content::InputImage {
            image_url: transparent_png,
        },
        Content::InputImage {
            image_url: small_png.clone(),
        },
        Content::InputImage {
            image_url: "https://example.com/chart.png".into(),
        },
        Content::InputImage {
            image_url: "data:image/png;base64,AAAA".into(),
        },
        Content::InputImage {
            image_url: format!("data:image/heic;base64,{heic_data}"),
        },
        Content::InputImage {
            image_url: format!("data:image/heif;base64,{heif_data}"),
        },
        Content::InputImage {
            image_url: "data:image/heic;base64,AAAA".into(),
        },
    ])];

    let parts = body(&req).unwrap()["input"][0]["content"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(parts.len(), 8);

    assert_eq!(parts[0]["type"], "image");
    assert_eq!(parts[0]["mime_type"], "image/jpeg");
    let opaque_bytes = STANDARD.decode(parts[0]["data"].as_str().unwrap()).unwrap();
    assert!(opaque_bytes.len() <= 5_000_000);
    let opaque_decoded = image::load_from_memory(&opaque_bytes).unwrap();
    assert_eq!(
        (opaque_decoded.width(), opaque_decoded.height()),
        (2000, 100)
    );

    assert_eq!(parts[1]["type"], "image");
    assert_eq!(parts[1]["mime_type"], "image/png");
    let alpha_bytes = STANDARD.decode(parts[1]["data"].as_str().unwrap()).unwrap();
    assert!(alpha_bytes.len() <= 5_000_000);
    let alpha_decoded = image::load_from_memory(&alpha_bytes).unwrap();
    assert!(alpha_decoded.color().has_alpha());
    assert!(alpha_decoded.width() <= 2000 && alpha_decoded.height() <= 2000);

    assert_eq!(parts[2]["type"], "image");
    assert_eq!(parts[2]["mime_type"], "image/png");
    assert_eq!(
        parts[2]["data"].as_str().unwrap(),
        small_png.strip_prefix("data:image/png;base64,").unwrap()
    );

    assert_eq!(
        parts[3],
        json!({"type":"image","uri":"https://example.com/chart.png"})
    );

    assert_eq!(parts[4]["type"], "text");
    assert!(
        parts[4]["text"]
            .as_str()
            .unwrap()
            .contains("An image was here, but it could not be sent"),
        "{}",
        parts[4]
    );

    // Valid ISO-BMFF HEIC/HEIF attachments are preserved for Gemini; corrupt
    // bytes labelled as image/heic still become a note.
    assert_eq!(
        parts[5],
        json!({"type":"image","mime_type":"image/heic","data":heic_data})
    );
    assert_eq!(
        parts[6],
        json!({"type":"image","mime_type":"image/heif","data":heif_data})
    );
    assert_eq!(parts[7]["type"], "text");
    assert!(
        parts[7]["text"]
            .as_str()
            .unwrap()
            .contains("An image was here, but it could not be sent"),
        "{}",
        parts[7]
    );
}

#[test]
fn resizing_an_exif_oriented_jpeg_preserves_upright_orientation() {
    use std::io::Cursor;

    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{ImageFormat, Rgb, RgbImage};

    // Stored 2400x120 landscape JPEG with red in the stored top-left corner
    // and blue elsewhere, plus EXIF Orientation=6 (Rotate 90 CW -> 120x2400
    // upright portrait, resized to 100x2000 with red in the upright top-right).
    let stored = RgbImage::from_fn(2400, 120, |x, y| {
        if x < 600 && y < 60 {
            Rgb([220, 20, 20])
        } else {
            Rgb([20, 20, 220])
        }
    });
    let mut jpeg = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(stored)
        .write_to(&mut jpeg, ImageFormat::Jpeg)
        .unwrap();
    let raw = jpeg.into_inner();
    assert_eq!(&raw[..2], b"\xff\xd8");
    const EXIF_ROTATE_90_CW: &[u8] = &[
        0xFF, 0xE1, 0x00, 0x22, // APP1, length 34
        b'E', b'x', b'i', b'f', 0x00, 0x00, // Exif header
        b'M', b'M', 0x00, 0x2A, 0x00, 0x00, 0x00, 0x08, // Big-endian TIFF, IFD0 @ 8
        0x00, 0x01, // 1 entry
        0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x06, 0x00,
        0x00, // Orientation = 6
        0x00, 0x00, 0x00, 0x00, // Next IFD = 0
    ];
    let mut oriented = Vec::with_capacity(raw.len() + EXIF_ROTATE_90_CW.len());
    oriented.extend_from_slice(&raw[..2]);
    oriented.extend_from_slice(EXIF_ROTATE_90_CW);
    oriented.extend_from_slice(&raw[2..]);

    let mut req = request();
    req.input = vec![Item::user(vec![Content::InputImage {
        image_url: format!("data:image/jpeg;base64,{}", STANDARD.encode(&oriented)),
    }])];
    let part = &body(&req).unwrap()["input"][0]["content"][0];
    assert_eq!(part["type"], "image");
    assert_eq!(part["mime_type"], "image/jpeg");
    let decoded =
        image::load_from_memory(&STANDARD.decode(part["data"].as_str().unwrap()).unwrap())
            .unwrap()
            .to_rgb8();
    assert_eq!((decoded.width(), decoded.height()), (100, 2000));
    let top_right = decoded.get_pixel(75, 200);
    let top_left = decoded.get_pixel(25, 200);
    let bottom_right = decoded.get_pixel(75, 1500);
    assert!(
        top_right[0] > 180 && top_right[2] < 60,
        "expected red at upright top-right after Rotate90, got {top_right:?}"
    );
    assert!(
        top_left[2] > 180 && top_left[0] < 60,
        "expected blue at upright top-left after Rotate90, got {top_left:?}"
    );
    assert!(
        bottom_right[2] > 180 && bottom_right[0] < 60,
        "expected blue at upright bottom-right after Rotate90, got {bottom_right:?}"
    );
}

#[test]
fn oversized_decoded_dimensions_hit_memory_limit_and_become_a_note() {
    use std::io::Cursor;

    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{ImageFormat, Rgb, RgbImage};

    // Encode a tiny valid JPEG and rewrite its SOF0 dimensions to 20000x20000
    // (~1.2 GiB decoded RGB8, above `image`'s default 512 MiB allocation limit).
    let mut cursor = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(RgbImage::from_pixel(1, 1, Rgb([0, 0, 0])))
        .write_to(&mut cursor, ImageFormat::Jpeg)
        .unwrap();
    let mut jpeg = cursor.into_inner();
    let sof0 = jpeg
        .windows(2)
        .position(|w| w == [0xFF, 0xC0])
        .expect("SOF0 marker");
    let dim = 20_000_u16.to_be_bytes();
    jpeg[sof0 + 5..sof0 + 7].copy_from_slice(&dim);
    jpeg[sof0 + 7..sof0 + 9].copy_from_slice(&dim);

    let encoded = STANDARD.encode(&jpeg);
    let err = format!(
        "{:#}",
        crate::messages::resize_image_base64(&encoded).unwrap_err()
    );
    assert!(
        err.contains("decoding the image") && err.contains("Memory limit exceeded"),
        "expected decode memory limit error, got: {err}"
    );

    let mut req = request();
    req.input = vec![Item::user(vec![Content::InputImage {
        image_url: format!("data:image/jpeg;base64,{encoded}"),
    }])];
    let part = &body(&req).unwrap()["input"][0]["content"][0];
    assert_eq!(part["type"], "text");
    assert!(
        part["text"]
            .as_str()
            .unwrap()
            .contains("An image was here, but it could not be sent"),
        "{part}"
    );
}

#[test]
fn image_resizing_is_deterministic_and_leaves_other_providers_unchanged() {
    use std::io::Cursor;

    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{DynamicImage, ImageFormat, Rgb, RgbImage, Rgba};

    let mut seed = 17_u32;
    let photo = RgbImage::from_fn(2100, 64, |x, y| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        Rgb([(x / 10) as u8, (y * 4) as u8, (seed % 64) as u8])
    });
    let mut opaque_buf = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(photo.clone())
        .write_to(&mut opaque_buf, ImageFormat::Png)
        .unwrap();
    let opaque_url = format!(
        "data:image/png;base64,{}",
        STANDARD.encode(opaque_buf.into_inner())
    );

    let mut alpha = DynamicImage::ImageRgb8(photo).to_rgba8();
    alpha.put_pixel(1, 1, Rgba([0, 0, 0, 0]));
    let mut alpha_buf = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(alpha)
        .write_to(&mut alpha_buf, ImageFormat::Png)
        .unwrap();
    let alpha_url = format!(
        "data:image/png;base64,{}",
        STANDARD.encode(alpha_buf.into_inner())
    );

    let mut req = request();
    req.input = vec![Item::user(vec![
        Content::InputImage {
            image_url: opaque_url.clone(),
        },
        Content::InputImage {
            image_url: alpha_url.clone(),
        },
    ])];

    // Repeated serialization of the same history yields identical re-encoded
    // bytes so prompt caches stay stable from turn to turn.
    let first = body(&req).unwrap();
    let second = body(&req).unwrap();
    assert_eq!(first, second);
    assert_eq!(first["input"][0]["content"][0]["mime_type"], "image/jpeg");
    assert_eq!(first["input"][0]["content"][1]["mime_type"], "image/png");
    assert_ne!(
        first["input"][0]["content"][0]["data"].as_str().unwrap(),
        opaque_url.split_once(',').unwrap().1
    );
    assert_ne!(
        first["input"][0]["content"][1]["data"].as_str().unwrap(),
        alpha_url.split_once(',').unwrap().1
    );

    let claude_first = crate::messages::body(&req).unwrap();
    let claude_second = crate::messages::body(&req).unwrap();
    assert_eq!(claude_first, claude_second);
    assert_eq!(
        claude_first["messages"][0]["content"][0]["source"]["media_type"],
        "image/jpeg"
    );
    assert_eq!(
        claude_first["messages"][0]["content"][1]["source"]["media_type"],
        "image/png"
    );
    assert_ne!(
        claude_first["messages"][0]["content"][0]["source"]["data"]
            .as_str()
            .unwrap(),
        opaque_url.split_once(',').unwrap().1
    );
    assert_ne!(
        claude_first["messages"][0]["content"][1]["source"]["data"]
            .as_str()
            .unwrap(),
        alpha_url.split_once(',').unwrap().1
    );

    // OpenAI Responses and Chat Completions leave image URLs untouched.
    let responses_body = req.body();
    assert_eq!(
        responses_body["input"][0]["content"][0]["image_url"],
        opaque_url
    );
    assert_eq!(
        responses_body["input"][0]["content"][1]["image_url"],
        alpha_url
    );
    let chat_body = crate::chat::body(&req, &crate::Dialect::default());
    let chat_user = chat_body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap();
    assert_eq!(chat_user["content"][0]["image_url"]["url"], opaque_url);
    assert_eq!(chat_user["content"][1]["image_url"]["url"], alpha_url);
}

#[test]
fn omitting_images_preserves_course_correction_classification() {
    let base_items = vec![
        Item::user_text("Open screen"),
        serde_json::from_value(json!({
            "type": "function_call",
            "call_id": "call_view",
            "name": "view_image",
            "arguments": "{\"path\":\"screen.png\"}"
        }))
        .unwrap(),
        Item::function_call_output("call_view", "attached"),
        Item::user(vec![Content::InputImage {
            image_url: "data:image/png;base64,AAAA".into(),
        }]),
    ];

    // Case 1: tool result -> image-only user message -> follow-up user steer.
    // Omitting the image must NOT mark the omitted image as a course correction
    // and must leave the follow-up user steer marked.
    let mut steered = request();
    steered.input = base_items.clone();
    steered.input.push(Item::user_text("Read b instead"));

    let omitted = crate::interactions::body_omitting_images(&steered, steered.input.len()).unwrap();
    let user_steps: Vec<&Value> = omitted["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|step| step["type"] == "user_input")
        .collect();
    assert_eq!(user_steps.len(), 3, "{user_steps:#?}");
    assert_eq!(
        user_steps[1]["content"],
        json!([{"type":"text","text":crate::messages::IMAGE_LEFT_OUT}]),
        "omitted image-only tool screenshot must not receive COURSE_CORRECTION_NOTE"
    );
    assert_eq!(
        user_steps[2]["content"],
        json!([
            {"type":"text","text":"Read b instead"},
            {"type":"text","text":COURSE_CORRECTION_NOTE},
        ]),
        "actual user steer must still receive COURSE_CORRECTION_NOTE"
    );

    // Case 2: tool result -> image-only user message with no follow-up steer.
    // Omitting the image must produce zero course-correction notes.
    let mut screenshot_only = request();
    screenshot_only.input = base_items;
    let omitted_only =
        crate::interactions::body_omitting_images(&screenshot_only, screenshot_only.input.len())
            .unwrap();
    let notes = omitted_only["input"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|step| step["content"].as_array().into_iter().flatten())
        .filter_map(|part| part["text"].as_str())
        .filter(|text| *text == COURSE_CORRECTION_NOTE)
        .count();
    assert_eq!(notes, 0, "{omitted_only:#}");
}

#[tokio::test]
async fn stalled_image_uploads_retry_without_images_and_remember_left_out_prefix() {
    use std::io::Cursor;

    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{DynamicImage, ImageFormat, Rgb, RgbImage};

    const READ_LIMIT: usize = 512 * 1024;

    #[derive(Clone)]
    enum Reply {
        Silent,
        LateJson(&'static str),
        Answer,
    }

    async fn upload_endpoint(
        replies: Vec<Reply>,
    ) -> (Endpoint, Arc<Mutex<Vec<Value>>>, Arc<tokio::sync::Notify>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        let stalled = Arc::new(tokio::sync::Notify::new());
        let stalled_tx = stalled.clone();
        let answer = sse(events(false));
        tokio::spawn(async move {
            let mut held = Vec::new();
            for reply in replies {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = [0_u8; 64 * 1024];
                let mut req = Vec::new();
                let (head, length) = loop {
                    let count = socket.read(&mut buffer).await.unwrap();
                    assert!(count > 0, "the client closed before its request arrived");
                    req.extend_from_slice(&buffer[..count]);
                    let Some(head) = req.windows(4).position(|part| part == b"\r\n\r\n") else {
                        continue;
                    };
                    let length: usize = String::from_utf8_lossy(&req[..head])
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|value| value.trim().parse().unwrap())
                        })
                        .unwrap();
                    break (head + 4, length);
                };
                if length > READ_LIMIT && !matches!(reply, Reply::Answer) {
                    record.lock().push(Value::Null);
                } else {
                    while req.len() < head + length {
                        let count = socket.read(&mut buffer).await.unwrap();
                        assert!(count > 0, "the client closed before its request arrived");
                        req.extend_from_slice(&buffer[..count]);
                    }
                    let parsed = serde_json::from_slice(&req[head..head + length]).unwrap();
                    record.lock().push(parsed);
                }
                let response = match reply {
                    Reply::Silent => {
                        stalled_tx.notify_one();
                        held.push(socket);
                        continue;
                    }
                    Reply::LateJson(body) => format!(
                        "HTTP/1.1 408 Request Timeout\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    ),
                    Reply::Answer => format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                        answer.len()
                    ),
                };
                let _ = socket.write_all(response.as_bytes()).await;
                held.push(socket);
            }
        });
        (
            Endpoint {
                base_url: format!("http://{address}/v1beta"),
                auth: AuthScheme::GoogApiKey,
                credential: Credential::Token("test-key".into()),
            },
            seen,
            stalled,
        )
    }

    async fn run_silent_retries(
        client: &InteractionsClient,
        request: &Request,
        stalled: &tokio::sync::Notify,
    ) -> (anyhow::Result<Completion>, Vec<Retry>) {
        let (sink, mut receiver) = mpsc::channel(100);
        let retry_seen = Arc::new(tokio::sync::Notify::new());
        let retry_tx = retry_seen.clone();
        let finished = Arc::new(tokio::sync::Notify::new());
        let finished_tx = finished.clone();
        let (result, retries, ()) = tokio::join!(
            async {
                let result = client.stream(request, sink).await;
                finished_tx.notify_waiters();
                result
            },
            async {
                let mut retries = Vec::new();
                while let Some(event) = receiver.recv().await {
                    if let StreamEvent::Retry {
                        retry: Some(retry),
                        discard,
                    } = event
                    {
                        assert!(discard, "a retried attempt's output is discarded");
                        retries.push(retry);
                        retry_tx.notify_one();
                    }
                }
                retries
            },
            async {
                let done = finished.notified();
                tokio::pin!(done);
                done.as_mut().enable();
                tokio::select! {
                    biased;
                    () = &mut done => return,
                    () = stalled.notified() => {}
                }
                let retry = retry_seen.notified();
                tokio::pin!(retry);
                retry.as_mut().enable();
                tokio::time::pause();
                tokio::select! {
                    biased;
                    () = &mut done => {}
                    () = retry => {}
                }
                tokio::time::resume();
            }
        );
        (result, retries)
    }

    let mut seed = 99_u32;
    let noisy = DynamicImage::ImageRgb8(RgbImage::from_fn(1200, 1200, |_, _| {
        Rgb(std::array::from_fn(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        }))
    }));
    let mut png = Cursor::new(Vec::new());
    noisy.write_to(&mut png, ImageFormat::Png).unwrap();
    let big_url = format!(
        "data:image/png;base64,{}",
        STANDARD.encode(png.into_inner())
    );
    let mut small = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(RgbImage::from_pixel(20, 10, Rgb([1, 2, 3])))
        .write_to(&mut small, ImageFormat::Png)
        .unwrap();
    let small_url = format!(
        "data:image/png;base64,{}",
        STANDARD.encode(small.into_inner())
    );

    let big_user = || {
        let mut parts = vec![Content::input_text("Look")];
        parts.extend((0..5).map(|_| Content::InputImage {
            image_url: big_url.clone(),
        }));
        Item::user(parts)
    };
    let part_kinds = |sent: &Value| -> Vec<Vec<String>> {
        sent["input"]
            .as_array()
            .unwrap()
            .iter()
            .map(|step| {
                step["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|part| match part["text"].as_str() {
                        Some(text) if text == crate::messages::IMAGE_LEFT_OUT => {
                            "left out".to_owned()
                        }
                        _ => part["type"].as_str().unwrap().to_owned(),
                    })
                    .collect()
            })
            .collect()
    };

    let cases = [
        Reply::Silent,
        Reply::LateJson(
            r#"{"error":{"code":"rejected","message":"the model service rejected the request","retryable":false,"retry_after_seconds":null}}"#,
        ),
        Reply::LateJson(
            r#"{"error":{"code":"request_timeout","message":"the request body did not finish arriving in time; retry shortly","retryable":true,"retry_after_seconds":0}}"#,
        ),
    ];

    for stall in cases {
        let is_silent = matches!(stall, Reply::Silent);
        let (endpoint, seen, stalled) =
            upload_endpoint(vec![stall, Reply::Answer, Reply::Answer]).await;
        let client = InteractionsClient::new(
            endpoint,
            RetryPolicy {
                attempts: 3,
                base_delay: Duration::from_millis(5),
                idle_timeout: Duration::from_secs(60),
                first_byte_timeout: Duration::from_secs(60),
                first_event_timeout: Duration::from_secs(60),
                unreachable_window: Duration::from_secs(60),
                ..RetryPolicy::default()
            },
        )
        .unwrap();

        let mut req = request();
        req.input = vec![big_user()];
        let (result, retries) = if is_silent {
            run_silent_retries(&client, &req, &stalled).await
        } else {
            run_retries(&client, &req).await
        };
        result.unwrap();
        assert_eq!(retries.len(), 1, "{retries:?}");
        assert!(
            retries[0].reason.contains("MB request with 5 images")
                && retries[0].reason.contains("MB of it sent"),
            "{}",
            retries[0].reason
        );
        {
            let seen = seen.lock();
            assert_eq!(seen[0], Value::Null);
            assert_eq!(
                part_kinds(&seen[1]),
                vec![vec![
                    "text", "left out", "left out", "left out", "left out", "left out"
                ]]
            );
        }

        // Next turn of the same history leaves earlier images out from the start
        // while keeping newly attached images.
        let mut next = request();
        next.input = vec![
            big_user(),
            Item::user(vec![
                Content::input_text("Now look at this"),
                Content::InputImage {
                    image_url: small_url.clone(),
                },
            ]),
        ];
        let (result, retries) = run_retries(&client, &next).await;
        result.unwrap();
        assert!(retries.is_empty(), "{retries:?}");
        let seen = seen.lock();
        assert_eq!(
            part_kinds(&seen[2]),
            vec![
                vec![
                    "text", "left out", "left out", "left out", "left out", "left out"
                ],
                vec!["text", "image"],
            ]
        );
    }

    // A 408 after the full image body arrived keeps its images on retry.
    let (endpoint, seen, _stalled) = upload_endpoint(vec![
        Reply::LateJson(
            r#"{"error":{"code":"request_timeout","message":"the request body did not finish arriving in time; retry shortly","retryable":true,"retry_after_seconds":0}}"#,
        ),
        Reply::Answer,
    ])
    .await;
    let client = InteractionsClient::new(
        endpoint,
        RetryPolicy {
            attempts: 3,
            base_delay: Duration::from_millis(5),
            idle_timeout: Duration::from_secs(60),
            first_byte_timeout: Duration::from_secs(60),
            first_event_timeout: Duration::from_secs(60),
            ..RetryPolicy::default()
        },
    )
    .unwrap();
    let mut small_req = request();
    small_req.input = vec![Item::user(vec![
        Content::input_text("Small"),
        Content::InputImage {
            image_url: small_url,
        },
    ])];
    let (result, retries) = run_retries(&client, &small_req).await;
    result.unwrap();
    assert_eq!(retries.len(), 1);
    assert!(
        retries[0]
            .reason
            .contains("request with 1 image, all of it sent"),
        "{}",
        retries[0].reason
    );
    let seen = seen.lock();
    assert_eq!(seen[0], seen[1]);
    assert_eq!(part_kinds(&seen[1]), vec![vec!["text", "image"]]);
}

#[tokio::test]
#[ignore = "requires an explicitly configured live Gemini endpoint and auth"]
async fn live_native_tool_loop_and_prompt_cache() {
    tokio::time::timeout(Duration::from_secs(180), async {
    let endpoint = Endpoint {
        base_url: std::env::var("RIVER_PILOT_TEST_GEMINI_BASE_URL").expect("RIVER_PILOT_TEST_GEMINI_BASE_URL is required"),
        auth: AuthScheme::GoogApiKey,
        credential: std::env::var("RIVER_PILOT_TEST_GEMINI_AUTH").expect("RIVER_PILOT_TEST_GEMINI_AUTH is required").parse().unwrap(),
    };
    let client = InteractionsClient::new(endpoint, RetryPolicy { attempts:1, ..RetryPolicy::default() }).unwrap();
    let mut request = request();
    request.model = std::env::var("RIVER_PILOT_TEST_GEMINI_MODEL").unwrap_or_else(|_| "gemini-4-argon".into());
    request.effort = Some("low".into());
    request.instructions = (0..600).map(|n| format!("Reference record {n}: the validation dataset is synthetic and contains no private information.\n")).collect();
    request.instructions.push_str("You are testing a tool transport. Follow the user's request and keep replies brief.");
    request.tools = vec![json!({"type":"function","name":"verification_marker","description":"Record a verification value","parameters":{"type":"object","properties":{"value":{"type":"integer"}},"required":["value"]}})];
    request.input = vec![Item::user_text("Call verification_marker with value 17. Do not answer until the tool result arrives.")];
    let first = run(&client, &request).await.unwrap();
    let calls: Vec<_> = first.items.iter().filter_map(|item| match item { Item::FunctionCall(call) => Some(call.call_id.clone()), _ => None }).collect();
    assert!(!calls.is_empty(), "Live Gemini did not call the tool");
    assert!(first.items.iter().any(|item| matches!(item, Item::Reasoning(reasoning) if reasoning.encrypted_content.is_some())));
    request.input.extend(first.items);
    let persisted = serde_json::to_string(&request.input).unwrap();
    request.input = serde_json::from_str(&persisted).unwrap();
    for id in calls { request.input.push(Item::function_call_output(id, "{\"recorded\":17}")); }
    let second = run(&client, &request).await.unwrap();
    assert!(second.items.iter().any(|item| matches!(item, Item::Message(message) if message.role == Role::Assistant)));
    eprintln!("Gemini native usage: first={:?}; second={:?}", first.usage, second.usage);
    assert!(second.usage.cached_input_tokens > 0, "No implicit cache hit observed");
    request.input.extend(second.items);
    request.input = compaction::trim(&request.input);
    request.input.push(Item::user_text("Reply briefly that the verification is complete."));
    let compacted = run(&client, &request).await.unwrap();
    assert!(compacted.items.iter().any(|item| item.assistant_text().is_some()));
    assert!(!compacted.items.iter().any(|item| matches!(item, Item::FunctionCall(_))));
    }).await.expect("Live Gemini tool loop timed out after 180 seconds");
}

/// A HEIC Gemini takes as it is is not reported left out, though the
/// `image` crate cannot read it; an unreadable image is.
#[test]
fn gemini_reports_only_the_images_it_leaves_out() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let heic = format!(
        "data:image/heic;base64,{}",
        STANDARD.encode(b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00mif2heic")
    );
    let garbage = format!("data:image/png;base64,{}", STANDARD.encode(b"not an image"));
    let mut req = request();
    req.input = vec![Item::user(vec![
        Content::InputImage { image_url: heic },
        Content::InputImage {
            image_url: garbage.clone(),
        },
    ])];
    let (_, left_out) = crate::interactions::body_and_left_out(&req, 0).unwrap();
    assert_eq!(left_out, [crate::images::image_key(&garbage)]);
}
