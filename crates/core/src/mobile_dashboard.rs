use std::collections::HashMap;

use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{client_view, redact, status_board, store::Store};

pub const ROW_LIMIT: usize = 100;
pub const BYTE_LIMIT: usize = 256 * 1024;
pub const OPEN_LIMIT: usize = 1000;

/// What the phone asks along with a dashboard: the open PR URLs it holds
/// from every host, so `settled` can retire the stale ones.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Args {
    pub open: Vec<String>,
}

/// This host's open PRs and recent history for the phone, plus `settled`:
/// `[url, lastCheckedAt]` for each of `args.open` that this host saw leave
/// the open state, the contract `status_board::stats` gives linked hosts.
pub fn read(store: &Store, args: Args) -> Result<Value> {
    let mut open = args.open;
    open.sort();
    open.dedup();
    ensure!(
        open.len() <= OPEN_LIMIT,
        "The dashboard call asked to settle {} PR URLs; one call settles at most {OPEN_LIMIT}",
        open.len()
    );
    let settled = status_board::settled(&store.conn, Some(open.as_slice()))?;
    let mut view = json!({"threads": store.threads()?});
    client_view::snapshot(&mut view);
    let threads: HashMap<&str, &Value> = view["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|thread| thread["id"].as_str().map(|id| (id, thread)))
        .collect();
    let index = store.open_pr_index()?;
    let mut prs = Vec::new();
    let mut total_prs = 0;
    for pr in index["prs"].as_array().into_iter().flatten() {
        let Some(thread) = pr["threadId"].as_str().and_then(|id| threads.get(id)) else {
            continue;
        };
        total_prs += 1;
        if prs.len() < ROW_LIMIT {
            prs.push(json!({
                "id": pr["id"], "url": pr["url"], "number": pr["number"],
                "threadId": pr["threadId"], "threadHost": thread["host"], "threadTitle": clipped(&thread["title"], 240),
                "title": clipped(&pr["title"], 500), "state": pr["state"],
                "isDraft": pr["isDraft"], "checks": pr["checks"],
                "reviewDecision": pr["reviewDecision"], "mergeQueue": pr["mergeQueue"]["state"],
                "autoMerge": pr["autoMerge"].is_object(), "lastCheckedAt": pr["lastCheckedAt"],
            }));
        }
    }
    let page = status_board::client_page(&store.conn, &store.host, ROW_LIMIT)?;
    let history: Vec<Value> = page["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|event| {
            let id = event["recordThreadId"].as_str()?;
            let thread = threads.get(id)?;
            let text = event["parts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|part| part["title"].as_str().or(part["label"].as_str()))
                .collect::<Vec<_>>()
                .join(" ");
            let event_id = if matches!(event["kind"].as_str(), Some("pr_open" | "pr_merge" | "merge")) {
                event["parts"].as_array().and_then(|parts| parts.iter().find_map(|part| part["url"].as_str()))
                    .map(|url| json!(format!("pr:{url}:{}:{}", event["kind"].as_str().unwrap_or_default(), event["at"].as_str().unwrap_or_default())))
                    .unwrap_or_else(|| event["id"].clone())
            } else {
                event["id"].clone()
            };
            Some(json!({
                "id": event_id, "threadId": id, "threadHost": thread["host"], "threadTitle": clipped(&thread["title"], 240),
                "at": event["at"], "kind": event["kind"], "text": clipped(&json!(text), 1000),
            }))
        })
        .collect();
    let mut result = json!({
        "prs": prs, "history": history, "settled": settled, "totalPRs": total_prs,
        "moreHistory": !page["before"].is_null(), "truncated": false,
    });
    redact::value(&mut result);
    let mut bytes = serde_json::to_vec(&result)?.len();
    while bytes > BYTE_LIMIT {
        result["truncated"] = json!(true);
        let Some(key) = ["history", "prs"]
            .into_iter()
            .find(|key| result[*key].as_array().is_some_and(|rows| !rows.is_empty()))
        else {
            bail!(
                "The dashboard's {} settled PRs for {} asked URLs take {bytes} bytes, over the {BYTE_LIMIT}-byte response limit",
                result["settled"].as_array().map_or(0, Vec::len),
                open.len()
            );
        };
        if key == "history" {
            result["moreHistory"] = json!(true);
        }
        let Some(row) = result[key].as_array_mut().and_then(Vec::pop) else {
            break;
        };
        bytes = bytes.saturating_sub(serde_json::to_vec(&row)?.len());
    }
    Ok(result)
}

fn clipped(value: &Value, limit: usize) -> String {
    let text = value.as_str().unwrap_or_default();
    let redacted = redact::text(text);
    redacted
        .as_deref()
        .unwrap_or(text)
        .chars()
        .take(limit)
        .collect()
}
