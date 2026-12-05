//! What a client (an app window or a phone) is shown of a deleted thread:
//! nothing, in shapes every released client already removes. Daemons keep
//! the tombstone between themselves; each client-facing event, snapshot and
//! row read goes through this module on its way out.

use anyhow::Result;
use serde_json::Value;

use crate::log;

/// A `river-pilot-event` payload as a client reads it: a deleted thread's
/// announcement is a `threadDeleted`, marked `deleted` so a client that
/// knows the field never shows that id again.
pub fn event(payload: &Value) -> Value {
    if deleted(&payload["thread"]) {
        return serde_json::json!({
            "kind": "threadDeleted",
            "threadId": payload["threadId"],
            "deleted": true,
        });
    }
    payload.clone()
}

/// A broadcast frame (`{"event":..,"payload":..}`) as a client reads it, or
/// `None` when it goes out unchanged.
pub fn line(line: &str) -> Option<String> {
    if !line.contains(r#""deleted":true"#) {
        return None;
    }
    let mut frame: Value = serde_json::from_str(line).ok()?;
    if frame["event"] != "river-pilot-event" || !deleted(&frame["payload"]["thread"]) {
        return None;
    }
    frame["payload"] = event(&frame["payload"]);
    serde_json::to_string(&frame).ok()
}

/// A `startup_snapshot` as a client reads it: deleted threads and their
/// rows left out, returning the deleted thread ids that were removed.
pub fn snapshot(snapshot: &mut Value) -> Vec<String> {
    let gone: Vec<String> = snapshot["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|thread| deleted(thread))
        .filter_map(|thread| thread["id"].as_str().map(str::to_owned))
        .collect();
    if gone.is_empty() {
        return gone;
    }
    let is_gone = |id: &Value| id.as_str().is_some_and(|id| gone.iter().any(|g| g == id));
    for (key, field) in [
        ("threads", "id"),
        ("items", "threadId"),
        ("queued", "threadId"),
    ] {
        if let Some(rows) = snapshot[key].as_array_mut() {
            rows.retain(|row| !is_gone(&row[field]));
        }
    }
    if let Some(requests) = snapshot["outstandingRequests"].as_array_mut() {
        requests.retain(|request| !is_gone(&request["callerId"]) && !is_gone(&request["threadId"]));
    }
    for key in ["alerts", "inboxPending", "activity"] {
        if let Some(by_thread) = snapshot[key].as_object_mut() {
            by_thread.retain(|id, _| !gone.contains(id));
        }
    }
    gone
}

/// Change-log rows as a client reads them: a deleted thread's row is a
/// removal, which takes its other rows with it, and none of its rows is
/// sent live.
pub fn rows(batch: &mut log::Batch) -> Result<()> {
    let mut gone = Vec::new();
    for entry in &mut batch.entries {
        if entry.tbl == "threads"
            && let Some(row) = &entry.row
            && row.get().contains(r#""deleted":true"#)
            && deleted(&serde_json::from_str::<Value>(row.get())?["body"])
        {
            entry.row = None;
            gone.push(entry.key.clone());
        }
    }
    if gone.is_empty() {
        return Ok(());
    }
    for entry in &mut batch.entries {
        if entry.tbl != "threads"
            && entry
                .thread
                .as_ref()
                .is_some_and(|thread| gone.contains(thread))
        {
            entry.row = None;
        }
    }
    Ok(())
}

fn deleted(thread: &Value) -> bool {
    thread["deleted"] == true
}
