use anyhow::Result;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    item_pages::{BodyArgs, ItemsArgs, Part, body, headers},
    projector::backfill,
    projector_tests::{caught_up, core, thread},
    turn_rows_tests::{call, write},
};

#[tokio::test]
async fn a_rows_items_page_as_headers_without_tool_output() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Opened")?;
    write(&core, &id, "ask", "user", json!({"text": "Do it"}))?;
    for index in 0..40 {
        call(&core, &id, &format!("call-{index}"), "complete")?;
    }
    let output = "printed ".repeat(600);
    write(
        &core,
        &id,
        "ran",
        "tool",
        json!({
            "text": format!("bash {{\"command\":\"ls\"}}\n{output}"),
            "tool": {"name": "bash", "arguments": "{\"command\":\"ls\"}", "output": output},
        }),
    )?;
    write(
        &core,
        &id,
        "think",
        "reasoning",
        json!({"text": "t".repeat(5000)}),
    )?;
    caught_up(&core, after)?;
    let reader = core.state.reader.lock();
    let (from, through): (i64, i64) = reader.conn.query_row(
        "SELECT min(seq), max(through) FROM turns WHERE thread_id=?1",
        [&id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;

    let mut items = Vec::new();
    let mut next = Some(from);
    let mut pages = 0;
    while let Some(from) = next {
        let page = headers(
            &reader.conn,
            ItemsArgs {
                thread_id: id.clone(),
                from,
                through,
                limit_bytes: Some(2048),
            },
        )?;
        assert!(serde_json::to_vec(&page)?.len() < 8192);
        items.extend(page["items"].as_array().cloned().unwrap_or_default());
        next = page["next"].as_i64();
        pages += 1;
    }
    assert!(pages > 1, "43 headers do not fit 2 KiB");
    assert_eq!(items.len(), 43);
    assert_eq!(
        items
            .iter()
            .map(|item| item["id"].clone())
            .collect::<Vec<_>>()[..3],
        [json!("ask"), json!("call-0"), json!("call-1")]
    );
    let tool = &items[1]["tool"];
    assert_eq!(
        (&tool["name"], &tool["output"], &tool["outputBytes"]),
        (&json!("bash"), &Value::Null, &json!(4096)),
        "a header says how much output there is and carries none"
    );
    let ran = &items[41];
    assert_eq!(
        (&ran["id"], &ran["text"], &ran["tool"]["outputBytes"]),
        (&json!("ran"), &Value::Null, &json!(4800)),
        "a finished call's text repeats its output, so its header carries no text"
    );
    assert_eq!(ran["tool"]["arguments"], "{\"command\":\"ls\"}");
    assert!(!ran.to_string().contains("printed"));
    assert_eq!(items[42]["textBytes"], json!(5000));
    assert!(
        items
            .windows(2)
            .all(|pair| pair[0]["seq"].as_i64() < pair[1]["seq"].as_i64())
    );

    let none = ItemsArgs {
        thread_id: "no-such-thread".into(),
        from,
        through,
        limit_bytes: None,
    };
    assert!(headers(&reader.conn, none).is_err());
    drop(reader);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn an_items_text_and_output_page_by_byte_range() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Read")?;
    let said = "é".repeat(3000);
    write(&core, &id, "said", "assistant", json!({"text": said}))?;
    call(&core, &id, "ran", "complete")?;
    caught_up(&core, after)?;
    let reader = core.state.reader.lock();
    let chunk = |item: &str, part: Part, offset: usize, limit: usize| {
        body(
            &reader.conn,
            BodyArgs {
                thread_id: id.clone(),
                item_id: item.into(),
                part,
                offset,
                limit_bytes: Some(limit),
            },
        )
    };

    let mut text = String::new();
    let mut offset = Some(0);
    while let Some(from) = offset {
        let chunk = chunk("said", Part::Text, from as usize, 1025)?;
        assert_eq!(chunk["bytes"], json!(6000));
        let part = chunk["text"].as_str().unwrap();
        assert!(part.len() <= 1025 && !part.is_empty());
        text.push_str(part);
        offset = chunk["next"].as_u64();
    }
    assert_eq!(
        text, said,
        "chunks cut on character boundaries join to the text"
    );
    assert!(
        chunk("said", Part::Text, 1, 1024).is_err(),
        "an offset inside a character"
    );

    let output = chunk("ran", Part::Output, 0, 60_000)?;
    assert_eq!(
        (output["text"].as_str().map(str::len), &output["next"]),
        (Some(4096), &Value::Null)
    );
    assert_eq!(chunk("said", Part::Output, 0, 1024)?["bytes"], json!(0));
    assert!(chunk("no-such-item", Part::Text, 0, 1024).is_err());
    drop(reader);
    core.state.agent.shutdown();
    Ok(())
}

/// A client joins the chunks of one `hash`. A part written again at the
/// same length has the same `bytes` and another `hash`, also when the
/// write is to a running tool, which the log does not record.
#[tokio::test]
async fn a_chunk_names_the_bytes_it_was_cut_from() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Rewritten")?;
    let say = |letter: &str| {
        write(
            &core,
            &id,
            "said",
            "assistant",
            json!({"text": letter.repeat(3000)}),
        )
    };
    let tail = |letter: &str| {
        write(
            &core,
            &id,
            "tail",
            "tool",
            json!({"state": "running", "tool": {"name": "bash", "arguments": {}, "output": letter.repeat(4096)}}),
        )
    };
    let chunk = |item: &str, part: Part, offset: usize| -> Result<(Value, String)> {
        let chunk = body(
            &core.state.reader.lock().conn,
            BodyArgs {
                thread_id: id.clone(),
                item_id: item.into(),
                part,
                offset,
                limit_bytes: Some(1024),
            },
        )?;
        let hash = chunk["hash"].as_str().unwrap_or_default().to_owned();
        Ok((chunk["bytes"].clone(), hash))
    };
    say("a")?;
    tail("x")?;
    caught_up(&core, after)?;

    let first = chunk("said", Part::Text, 0)?;
    assert_eq!(first.1, hex::encode(Sha256::digest("a".repeat(3000))));
    assert_eq!(chunk("said", Part::Text, 1024)?, first, "a later chunk");
    say("b")?;
    let second = chunk("said", Part::Text, 1024)?;
    assert_eq!(second.0, first.0, "the same length");
    assert_ne!(second.1, first.1, "other bytes");
    say("a")?;
    assert_eq!(
        chunk("said", Part::Text, 0)?,
        first,
        "the first bytes again"
    );

    let running = chunk("tail", Part::Output, 0)?;
    assert_ne!(running.1, first.1);
    let logged = |item: &str| -> Result<i64> {
        Ok(core.state.store.lock().conn.query_row(
            "SELECT count(*) FROM log WHERE tbl='items' AND key=json_array(?1,?2)",
            [id.as_str(), item],
            |row| row.get(0),
        )?)
    };
    assert_eq!(logged("tail")?, 1);
    tail("y")?;
    assert_eq!(
        logged("tail")?,
        1,
        "a running tool's output is written without a log entry"
    );
    let rewritten = chunk("tail", Part::Output, 2048)?;
    assert_eq!(rewritten.0, running.0, "the same length");
    assert_ne!(rewritten.1, running.1, "other bytes");
    core.state.agent.shutdown();
    Ok(())
}
