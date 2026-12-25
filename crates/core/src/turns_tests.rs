use serde_json::{Value, json};

use crate::turns::{Class, Fold, HEAD, Row, class};

fn item(id: &str, kind: &str, more: Value) -> Value {
    let mut item =
        json!({"id": id, "threadId": "thread", "kind": kind, "state": "complete", "text": ""});
    for (key, value) in more.as_object().into_iter().flatten() {
        item[key] = value.clone();
    }
    item
}

fn said(id: &str, text: &str) -> Value {
    item(id, "assistant", json!({"text": text}))
}

fn tool(id: &str, name: &str) -> Value {
    item(
        id,
        "tool",
        json!({"tool": {"name": name, "arguments": {}, "output": "out"}}),
    )
}

fn prompt(id: &str) -> Value {
    item(
        id,
        "user",
        json!({"text": "Do it", "message": {"type": "text", "text": "Do it"}}),
    )
}

fn fold(items: &[Value], from: usize) -> Vec<Row> {
    let mut fold = Fold::default();
    let mut rows = Vec::new();
    for (index, item) in items.iter().enumerate().skip(from) {
        rows.extend(fold.push(index as i64 + 1, item.clone()));
    }
    rows.extend(fold.finish());
    rows
}

fn entries(row: &Row) -> Vec<Value> {
    serde_json::from_str::<Value>(&row.body).unwrap()["entries"]
        .as_array()
        .unwrap()
        .clone()
}

fn shown(rows: &[Row]) -> Vec<(String, String)> {
    rows.iter()
        .flat_map(entries)
        .map(|entry| {
            (
                entry["kind"].as_str().unwrap().to_owned(),
                entry["id"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn pairs(shown: &[(&str, &str)]) -> Vec<(String, String)> {
    shown
        .iter()
        .map(|(kind, id)| ((*kind).to_owned(), (*id).to_owned()))
        .collect()
}

#[test]
fn a_fold_shows_what_the_updates_view_shows() {
    let watch = |id: &str, at: &str| {
        item(
            id,
            "peer",
            json!({"at": at, "from": "captain", "peer": {"kind": "watch"}}),
        )
    };
    let items = [
        tool("work-first", "read_thread"),
        said("prose-a", "Captain is rebuilding the image now"),
        watch("digest-first", "2026-10-26T20:44:00Z"),
        watch("digest-second", "2026-10-26T20:43:00Z"),
        item(
            "prose-b",
            "assistant",
            json!({"reply": true, "text": "The reviewer confirmed"}),
        ),
        item(
            "prose-c",
            "assistant",
            json!({"reply": true, "text": "The worker reports green"}),
        ),
        tool("work-second", "pr_status"),
        said("prose-d", "The pr_status is in flight"),
        said("prose-e", "Verified myself"),
        tool("notify", "notify_user"),
        item(
            "scratchpad",
            "tool",
            json!({"state": "running", "at": "2026-10-26T20:45:18.250Z", "tool": {"name": "scratchpad"}}),
        ),
        watch("digest-third", "2026-10-26T20:44:30Z"),
        watch("digest-fourth", "2026-10-26T20:45:18Z"),
    ];
    let rows = fold(&items, 0);
    assert_eq!(
        shown(&rows),
        pairs(&[
            ("work", "work-first"),
            ("assistant", "prose-a"),
            ("work", "digest-first"),
            ("assistant", "prose-b"),
            ("assistant", "prose-c"),
            ("work", "work-second"),
            ("assistant", "prose-d"),
            ("assistant", "prose-e"),
            ("work", "notify"),
        ])
    );
    let last = entries(&rows[0]).pop().unwrap();
    assert_eq!(
        (&last["events"], &last["unfinished"], &last["lastTool"]),
        (&json!(4), &json!(1), &json!("scratchpad")),
    );
    assert_eq!(
        (last["seq"].as_i64(), last["through"].as_i64()),
        (Some(10), Some(13))
    );
    assert_eq!(
        (&last["startAt"], &last["endAt"]),
        (
            &json!("2026-10-26T20:44:30Z"),
            &json!("2026-10-26T20:45:18.250Z")
        ),
        "the earliest and latest time of the run, whichever item carries them: the first has none"
    );
    let digests = &entries(&rows[0])[2];
    assert_eq!(
        (&digests["startAt"], &digests["endAt"]),
        (
            &json!("2026-10-26T20:43:00Z"),
            &json!("2026-10-26T20:44:00Z")
        ),
        "a peer event keeps its sender's time, so seq order is not time order"
    );
}

#[test]
fn machinery_between_replies_folds_into_one_work_entry() {
    let at = |second: u32| format!("2026-01-01T00:00:{second:02}Z");
    let items = [
        prompt("ask"),
        item("think", "reasoning", json!({"at": at(1)})),
        item(
            "call",
            "tool",
            json!({"at": at(2), "doneAt": at(9), "tool": {"name": "bash"}}),
        ),
        item(
            "aside",
            "assistant",
            json!({"at": at(3), "display": "background", "text": "Checking"}),
        ),
        item("event", "peer", json!({"at": at(4), "from": "other"})),
        item("tick", "user", json!({"at": at(5), "scheduled": true})),
        item(
            "note",
            "assistant",
            json!({"notification": true, "text": "Deployment finished."}),
        ),
        tool("read", "read_thread"),
        item(
            "done",
            "assistant",
            json!({"reply": true, "text": "All done."}),
        ),
    ];
    let rows = fold(&items, 0);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        shown(&rows),
        pairs(&[
            ("user", "ask"),
            ("work", "think"),
            ("assistant", "note"),
            ("work", "read"),
            ("assistant", "done"),
        ])
    );
    let work = &entries(&rows[0])[1];
    assert_eq!(
        (
            &work["events"],
            &work["startAt"],
            &work["endAt"],
            &work["lastTool"],
            &work["unfinished"]
        ),
        (
            &json!(4),
            &json!(at(1)),
            &json!(at(9)),
            &json!("bash"),
            &json!(0)
        ),
    );
    assert_eq!((rows[0].seq, rows[0].through, rows[0].items), (1, 9, 9));
}

#[test]
fn hidden_reasoning_keeps_its_range_and_timing_but_only_visible_work_counts() {
    let mut items = vec![tool("call", "bash")];
    items.extend((0..5391).map(|i| item(&format!("hidden-{i}"), "reasoning", json!({}))));
    items.push(item(
        "open",
        "reasoning",
        json!({"text": " \n", "state": "running", "at": "2026-01-01T00:05:55Z"}),
    ));
    let rows = fold(&items, 0);
    assert_eq!(rows.len(), 85);
    let work: Vec<_> = rows.iter().flat_map(entries).collect();
    assert_eq!(work.len(), rows.len());
    assert_eq!(work[0]["events"], 1);
    assert!(work[1..].iter().all(|entry| entry["events"] == 0));
    let last = work.last().unwrap();
    assert_eq!(last["unfinished"], 1);
    assert_eq!(last["through"], items.len());
    assert_eq!(last["endAt"], "2026-01-01T00:05:55Z");
    items.last_mut().unwrap()["text"] = json!("A summary");
    let tail = fold(&items, rows.last().unwrap().seq as usize - 1);
    assert_eq!(entries(&tail[0])[0]["events"], 1);
}

#[test]
fn a_prompt_starts_a_row_and_a_notice_or_a_thread_to_thread_request_does_not() {
    let request = item(
        "request",
        "user",
        json!({"from": "captain", "message": {"type": "request", "from": "captain", "text": "Report"}}),
    );
    let resumed = item(
        "resumed",
        "user",
        json!({"interruptedAt": "2026-01-01T00:00:00Z"}),
    );
    let notice = item(
        "reminder",
        "user",
        json!({"message": {"type": "notice", "notice": {"kind": "reminder", "text": "Look"}}}),
    );
    let answer = item("answer", "user", json!({"answerTo": "question"}));
    for (item, wanted) in [
        (&request, Class::Work),
        (&answer, Class::Prompt),
        (&resumed, Class::Work),
        (&notice, Class::Work),
    ] {
        assert_eq!(class(item), wanted, "{item}");
    }
    let items = [
        prompt("first"),
        said("reply", "Done"),
        notice,
        resumed,
        said("more", "Still done"),
        request,
        item(
            "ask",
            "question",
            json!({"state": "pending", "request": {"id": "q", "question": true}}),
        ),
        answer,
    ];
    let rows = fold(&items, 0);
    assert_eq!(
        rows.iter()
            .map(|row| (row.seq, row.through, row.items))
            .collect::<Vec<_>>(),
        [(1, 7, 7), (8, 8, 1)]
    );
    let first = entries(&rows[0]);
    assert_eq!(first.last().unwrap()["request"]["id"], "q");
    assert!(
        first
            .iter()
            .all(|entry| entry["id"] != "request" || entry["kind"] == "work"),
        "the request folds into work: {first:?}"
    );
}

#[test]
fn a_row_closes_at_its_item_and_byte_caps() {
    let mut items = vec![prompt("ask")];
    items.extend((0..200).map(|index| tool(&format!("call-{index}"), "bash")));
    let rows = fold(&items, 0);
    assert_eq!(
        rows.iter().map(|row| row.items).collect::<Vec<_>>(),
        [64, 64, 64, 9],
        "a run of calls is cut every 64 items, so no row is unbounded to fold again"
    );
    assert_eq!(
        rows.iter()
            .map(|row| entries(row).len())
            .collect::<Vec<_>>(),
        [2, 1, 1, 1]
    );
    let total: i64 = rows
        .iter()
        .flat_map(entries)
        .filter_map(|entry| entry["events"].as_i64())
        .sum();
    assert_eq!(total, 200);

    let long = "word ".repeat(600);
    let replies: Vec<Value> = (0..5)
        .map(|index| said(&format!("reply-{index}"), &long))
        .collect();
    let rows = fold(&replies, 0);
    assert_eq!(
        rows.iter().map(|row| row.items).collect::<Vec<_>>(),
        [1, 1, 1, 1, 1],
        "the entry after 1 KiB of entries starts a row"
    );
    assert!(rows.iter().all(|row| row.body.len() < 2 * HEAD));
    let short: Vec<Value> = (0..5)
        .map(|index| said(&format!("reply-{index}"), "A short reply."))
        .collect();
    assert_eq!(fold(&short, 0).len(), 1, "short entries share a row");
}

#[test]
fn a_fold_from_a_rows_first_item_rebuilds_the_rows_after_it() {
    let mut items = Vec::new();
    for turn in 0..6 {
        items.push(prompt(&format!("ask-{turn}")));
        for call in 0..(turn * 37) {
            items.push(tool(&format!("call-{turn}-{call}"), "bash"));
            if call % 11 == 10 {
                items.push(said(
                    &format!("say-{turn}-{call}"),
                    &"progress ".repeat(call),
                ));
            }
        }
        items.push(item(
            &format!("done-{turn}"),
            "assistant",
            json!({"reply": true, "text": "Done"}),
        ));
    }
    let rows = fold(&items, 0);
    assert!(rows.len() > 12);
    for (index, row) in rows.iter().enumerate() {
        assert_eq!(
            fold(&items, row.seq as usize - 1),
            rows[index..],
            "from the row at seq {}",
            row.seq
        );
    }
}

#[test]
fn an_entry_carries_a_head_and_never_running_text_or_tool_output() {
    let long = "é".repeat(HEAD);
    let items = [
        item(
            "ask",
            "user",
            json!({"text": long, "message": {"type": "text", "text": long}}),
        ),
        item(
            "streaming",
            "assistant",
            json!({"state": "running", "text": "partial"}),
        ),
        item(
            "approve",
            "approval",
            json!({"state": "pending", "tool": {"name": "bash", "arguments": {"command": "ls"}, "output": "secret"}}),
        ),
    ];
    let entries: Vec<Value> = fold(&items, 0).iter().flat_map(entries).collect();
    let head = entries[0]["text"].as_str().unwrap();
    assert!(head.len() <= HEAD && long.starts_with(head) && head.len() > HEAD - 4);
    assert_eq!(entries[0]["textBytes"], json!(long.len()));
    assert_eq!(
        entries[0]["message"],
        json!({"type": "text"}),
        "a message's text is the entry's text, carried once"
    );
    assert_eq!(
        (&entries[0]["seq"], &entries[0]["threadId"]),
        (&json!(1), &Value::Null)
    );
    assert_eq!(entries[1]["text"], "");
    assert_eq!(entries[1]["textBytes"], Value::Null);
    assert_eq!(
        entries[2]["tool"],
        json!({"name": "bash", "arguments": {"command": "ls"}})
    );
}

#[test]
fn an_assistant_item_that_said_nothing_is_counted_and_not_shown() {
    let items = [
        prompt("ask"),
        said("empty", "  "),
        tool("call", "bash"),
        item(
            "quiet",
            "assistant",
            json!({"display": "background", "text": ""}),
        ),
        said("done", "Done"),
    ];
    let rows = fold(&items, 0);
    assert_eq!(rows[0].items, 5);
    assert_eq!(
        shown(&rows),
        pairs(&[("user", "ask"), ("work", "call"), ("assistant", "done")])
    );
    assert_eq!(entries(&rows[0])[1]["events"], 1);
}

#[test]
fn a_request_from_another_thread_folds_and_a_created_plan_shows_as_its_card() {
    let request = item(
        "q",
        "user",
        json!({"text": "Digest", "message": {"type": "request", "text": "Digest"}}),
    );
    assert_eq!(class(&request), Class::Work);
    let older = item("o", "user", json!({"text": "Digest", "from": "worker"}));
    assert_eq!(class(&older), Class::Work, "a request from before messages");
    let output = json!({"id": "plan-1", "title": "Plan", "summary": "S", "text": "x".repeat(4000)});
    let plan = item(
        "p",
        "tool",
        json!({"tool": {"name": "create_plan", "arguments": {}, "output": output.to_string()}}),
    );
    assert_eq!(class(&plan), Class::Entry);
    let card: Value = serde_json::from_str(
        crate::turns::entry(plan.clone(), 3)["tool"]["output"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        card,
        json!({"id": "plan-1", "title": "Plan", "summary": "S"})
    );
    let forked = {
        let mut forked = plan.clone();
        forked["originThreadId"] = json!("other");
        forked
    };
    assert_eq!(class(&forked), Class::Work);
    assert_eq!(
        class(&tool("t", "create_plan")),
        Class::Work,
        "a failed or odd output is work"
    );
}

#[test]
fn a_whole_entry_keeps_a_running_reply_s_text_so_far_and_a_row_does_not() {
    let running = item(
        "r",
        "assistant",
        json!({"state": "running", "text": "So far"}),
    );
    assert_eq!(
        crate::turns::full_entry(running.clone(), 1)["text"],
        "So far"
    );
    assert_eq!(crate::turns::entry(running, 1)["text"], "");
}

#[test]
fn a_work_entry_carries_the_videos_its_calls_attached() {
    let call = |id: &str, path: &str, media: &str| {
        item(
            id,
            "tool",
            json!({"tool": {"name": "record", "arguments": {}}, "attachments": [{"path": path, "name": path, "mediaType": media}]}),
        )
    };
    let rows = fold(
        &[
            prompt("p"),
            call("a", "/a.mp4", "video/mp4"),
            call("b", "/b.png", "image/png"),
            call("c", "/a.mp4", "video/mp4"),
            said("r", "Done"),
        ],
        0,
    );
    let work = entries(&rows[0])
        .into_iter()
        .find(|entry| entry["kind"] == "work")
        .unwrap();
    assert_eq!(
        work["videos"],
        json!([{"path": "/a.mp4", "name": "/a.mp4", "mediaType": "video/mp4"}])
    );
}
