//! How provider-hosted web search shows in a transcript: each search (and
//! Anthropic's code execution around it) as a tool row, and each answer's
//! citations as clickable links.
//!
//! An OpenAI model writes a citation as a marker in private-use
//! characters, `<open>cite<separator>turn0view0<close>`, and the provider
//! replaces it with a link before the text arrives. It leaves the marker
//! in place when the search ran in an earlier call of the turn than the
//! answer. Nothing River Pilot receives says which page such a marker names, so
//! the answer is shown without it and links the pages the turn opened. What
//! the model writes for people through a tool, such as a notification, loses
//! the markers as it is recorded.

use std::collections::HashMap;

use river_pilot_harness::{
    hosted_search::{ANTHROPIC_BLOCK, OPENAI_CALL},
    item::{Content, Message},
};
use serde_json::{Value, json};

use crate::agent::ToolCall;

/// The row for a page an OpenAI search opened or searched within.
const OPEN_PAGE: &str = "open_page";

const MARKER_OPEN: char = '\u{e200}';
const MARKER_CLOSE: char = '\u{e201}';
const MARKER_SEPARATOR: char = '\u{e202}';
/// The longest marker body taken for one. Text past it is the answer's.
const MARKER_BYTES: usize = 512;

/// One hosted tool row. A later record with the same `id` completes it.
pub struct HostedTool {
    pub id: String,
    pub name: String,
    pub arguments: String,
    pub output: Option<String>,
    pub complete: bool,
}

/// The tool row for an `Item::Other` hosted record, or `None` for records
/// with nothing to show (the pause marker, unknown blocks).
pub fn hosted_tool(other: &Value, calls: &mut HashMap<String, ToolCall>) -> Option<HostedTool> {
    if !river_pilot_harness::hosted_search::is_visible_hosted_tool(other) {
        return None;
    }
    match other["type"].as_str()? {
        OPENAI_CALL => {
            let tool = openai_call(other)?;
            // Kept for the turn, so an answer whose citations arrive
            // unresolved can link the pages it read (`with_sources`). A
            // page that failed to open was not read.
            if other["status"] == "completed" && tool.name == OPEN_PAGE {
                calls.insert(
                    tool.id.clone(),
                    ToolCall {
                        name: tool.name.clone(),
                        arguments: tool.arguments.clone(),
                        awaiting_image: false,
                    },
                );
            }
            Some(tool)
        }
        ANTHROPIC_BLOCK => anthropic_block(&other["block"], calls),
        _ => None,
    }
}

/// `web_search_call`: running while `status` is not final; its `action` is
/// a search, an opened page, or a find within a page.
fn openai_call(call: &Value) -> Option<HostedTool> {
    let id = call["id"].as_str()?.to_owned();
    let action = &call["action"];
    // A page the search opened is its own row, `open_page`.
    let name = match action["type"].as_str() {
        Some("open_page" | "find_in_page") => OPEN_PAGE,
        _ => "web_search",
    };
    let arguments = match action["type"].as_str() {
        Some("search") => {
            let query = action["query"].as_str().map(str::to_owned).or_else(|| {
                action["queries"].as_array().map(|queries| {
                    queries
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" | ")
                })
            });
            json!({"query": query.unwrap_or_default()})
        }
        Some("open_page") => json!({"url": action["url"]}),
        Some("find_in_page") => json!({"url": action["url"], "pattern": action["pattern"]}),
        _ => json!({}),
    };
    let complete = matches!(
        call["status"].as_str(),
        Some("completed" | "failed" | "incomplete")
    );
    let output = complete.then(|| {
        let sources = urls(action["sources"].as_array());
        if call["status"] == "failed" {
            "Search failed".to_owned()
        } else {
            sources.join("\n")
        }
    });
    Some(HostedTool {
        id,
        name: name.to_owned(),
        arguments: arguments.to_string(),
        output,
        complete,
    })
}

/// A Messages server block: `server_tool_use` opens a row under its own id;
/// a `*_tool_result` completes the row its `tool_use_id` names.
fn anthropic_block(block: &Value, calls: &mut HashMap<String, ToolCall>) -> Option<HostedTool> {
    if block["type"] == "server_tool_use" {
        let id = block["id"].as_str()?.to_owned();
        let name = block["name"].as_str().unwrap_or("server_tool").to_owned();
        let arguments = block["input"].to_string();
        calls.insert(
            id.clone(),
            ToolCall {
                name: name.clone(),
                arguments: arguments.clone(),
                awaiting_image: false,
            },
        );
        return Some(HostedTool {
            id,
            name,
            arguments,
            output: None,
            complete: false,
        });
    }
    if !block["type"].as_str()?.ends_with("_tool_result") {
        return None;
    }
    let id = block["tool_use_id"].as_str()?.to_owned();
    let (name, arguments) = calls
        .get(&id)
        .map(|call| (call.name.clone(), call.arguments.clone()))
        .unwrap_or_else(|| ("server_tool".to_owned(), "{}".to_owned()));
    let content = &block["content"];
    let output = match content {
        Value::Array(results) => results
            .iter()
            .filter_map(|result| {
                let url = result["url"].as_str()?;
                Some(match result["title"].as_str() {
                    Some(title) => format!("{title} — {url}"),
                    None => url.to_owned(),
                })
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => match content["error_code"].as_str() {
            Some(code) => format!("Error: {code}"),
            None => content["stdout"]
                .as_str()
                .unwrap_or_default()
                .trim_end()
                .to_owned(),
        },
    };
    Some(HostedTool {
        id,
        name,
        arguments,
        output: Some(output),
        complete: true,
    })
}

fn urls(sources: Option<&Vec<Value>>) -> Vec<String> {
    sources
        .into_iter()
        .flatten()
        .filter_map(|source| source["url"].as_str().map(str::to_owned))
        .collect()
}

/// Forgets the pages opened so far: the next answer belongs to a new turn.
/// A live session forgets them when its turn ends, a replayed history at
/// each user message.
pub fn forget_pages(calls: &mut HashMap<String, ToolCall>) {
    calls.retain(|_, call| call.name != OPEN_PAGE);
}

/// The pages the turn's searches opened, in a fixed order.
fn opened_pages(calls: &HashMap<String, ToolCall>) -> Vec<String> {
    let mut pages: Vec<String> = calls
        .values()
        .filter(|call| call.name == OPEN_PAGE)
        .filter_map(|call| {
            serde_json::from_str::<Value>(&call.arguments).ok()?["url"]
                .as_str()
                .map(str::to_owned)
        })
        .collect();
    pages.sort();
    pages.dedup();
    pages
}

/// The length of the marker body `after` begins, through its close: a
/// lowercase kind, a separator, then the reference.
fn marker(after: &str) -> Option<usize> {
    let kind = after
        .bytes()
        .take_while(|byte| byte.is_ascii_lowercase() || *byte == b'_')
        .count();
    let reference = after[kind..].strip_prefix(MARKER_SEPARATOR)?;
    let end = reference.find([MARKER_OPEN, MARKER_CLOSE, '\n'])?;
    (kind > 0 && end <= MARKER_BYTES && reference[end..].starts_with(MARKER_CLOSE))
        .then(|| kind + MARKER_SEPARATOR.len_utf8() + end + MARKER_CLOSE.len_utf8())
}

/// Whether `after` could still become a marker body as more text streams in.
fn marker_begun(after: &str) -> bool {
    let kind = after
        .bytes()
        .take_while(|byte| byte.is_ascii_lowercase() || *byte == b'_')
        .count();
    match after[kind..].strip_prefix(MARKER_SEPARATOR) {
        Some(reference) => {
            kind > 0
                && reference.len() <= MARKER_BYTES
                && !reference.contains([MARKER_OPEN, MARKER_CLOSE, '\n'])
        }
        None => after.len() == kind,
    }
}

/// `text` without the citation markers a provider left unresolved. Other
/// private-use characters stay: fonts draw icons with them. While an answer
/// is `streaming`, a marker that has begun at the end of the text is held
/// back too, so no part of one is shown while it arrives.
pub fn without_markers(text: &str, streaming: bool) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(MARKER_OPEN) {
        let after = &rest[start + MARKER_OPEN.len_utf8()..];
        let end = match marker(after) {
            Some(end) => end,
            None if streaming && marker_begun(after) => after.len(),
            None => {
                shown.push_str(&rest[..start + MARKER_OPEN.len_utf8()]);
                rest = after;
                continue;
            }
        };
        shown.push_str(&rest[..start]);
        rest = &after[end..];
        // A marker follows its sentence after a space; that space goes
        // with it at the end of a line, and is not doubled inside one.
        if rest.is_empty() || rest.starts_with('\n') {
            shown.truncate(shown.trim_end_matches([' ', '\t']).len());
        } else if shown.ends_with(' ') && rest.starts_with(' ') {
            rest = &rest[1..];
        }
    }
    shown.push_str(rest);
    shown
}

/// Removes those markers from `text` a model wrote for people outside an
/// answer: a notification, a question, or a message to another thread. The
/// provider resolves no citations there. A Needs-you item keeps its words
/// as declared, which find it again; the window leaves the markers out
/// when it shows one (`withoutCitationMarkers`).
pub fn strip_markers(text: &mut String) {
    if text.contains(MARKER_OPEN) {
        *text = without_markers(text, false);
    }
}

/// `text` as [`strip_markers`] leaves it: what is recorded or shown.
pub fn stripped(text: &str) -> String {
    let mut text = text.to_owned();
    strip_markers(&mut text);
    text
}

/// `text` with a Sources line of Markdown links for every cited URL the
/// text does not already link. OpenAI writes its citations inline as links;
/// Anthropic's arrive beside the text. Both providers require that shown
/// answers carry clickable sources. An answer whose citations arrived as
/// unresolved markers loses the markers and links the pages in `calls`.
pub fn with_sources(text: String, message: &Message, calls: &HashMap<String, ToolCall>) -> String {
    let marked = text.len();
    let text = without_markers(&text, false);
    let pages = if text.len() < marked {
        opened_pages(calls)
    } else {
        Vec::new()
    };
    let mut seen = Vec::new();
    let mut links = Vec::new();
    for annotation in message.content.iter().flat_map(|part| match part {
        Content::OutputText { annotations, .. } => annotations.as_slice(),
        _ => &[],
    }) {
        let Some(url) = annotation["url"].as_str() else {
            continue;
        };
        if !(url.starts_with("https://") || url.starts_with("http://"))
            || text.contains(url)
            || seen.contains(&url)
        {
            continue;
        }
        seen.push(url);
        let title = annotation["title"]
            .as_str()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or(url)
            .replace(['[', ']'], "");
        links.push(format!("[{title}](<{url}>)"));
    }
    for url in &pages {
        let Some(page) = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
        else {
            continue;
        };
        if text.contains(url.as_str()) || seen.contains(&url.as_str()) {
            continue;
        }
        let page = page.trim_end_matches('/').replace(['[', ']'], "");
        links.push(format!("[{page}](<{url}>)"));
    }
    if links.is_empty() {
        text
    } else {
        format!("{text}\n\nSources: {}", links.join(" · "))
    }
}
