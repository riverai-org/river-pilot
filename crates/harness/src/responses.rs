use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque, hash_map::RandomState},
    future::Future,
    hash::BuildHasher,
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    sync::{Notify, mpsc},
    time::Instant,
};
use tracing::{info, warn};

pub use crate::{
    auth::{
        AuthScheme, Authorizer, Credential, Endpoint, SentResponse, SessionAuth, SessionCredentials,
    },
    backoff::{BusyScope, Gate, Probe, RateLimitRecord, SharedBackoff, WaveKind},
};
use crate::{
    clock,
    dialect::{Dialect, LateToolOutputs},
    item::{FunctionCall, Item, ReasoningSource, Role},
    request_body::RequestBody,
};

/// Counts what is written to it.
struct ByteCount(u64);

impl std::io::Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len() as u64;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Dialect {
    /// Refuses a `body` the service would not take (`max_request_bytes`),
    /// measured as it goes out: images and all.
    pub(crate) fn check_size(&self, body: &Value) -> Result<(), RequestError> {
        let Some(limit) = self.max_request_bytes else {
            return Ok(());
        };
        let mut size = ByteCount(0);
        serde_json::to_writer(&mut size, body)
            .map_err(|error| RequestError::Terminal(format!("measuring the request: {error}")))?;
        if size.0 <= limit {
            return Ok(());
        }
        info!(
            size = size.0,
            limit, "a request is larger than its service takes; not sending it"
        );
        Err(RequestError::OverSizeLimit {
            size: size.0,
            limit,
        })
    }

    /// The source this dialect's reasoning items carry.
    pub fn reasoning_source(&self) -> ReasoningSource {
        ReasoningSource::scope(if self.reasoning_scope.is_empty() {
            ReasoningSource::LEGACY_SCOPE
        } else {
            &self.reasoning_scope
        })
    }

    fn output_item(&self, value: Value) -> Result<Item, RequestError> {
        let mut item = serde_json::from_value::<Item>(value)
            .map_err(|error| RequestError::Terminal(format!("invalid output item: {error}")))?;
        if let Item::Reasoning(reasoning) = &mut item {
            reasoning.source = Some(self.reasoning_source());
        }
        Ok(item)
    }

    /// Whether a refused response's headers say the account's quota is
    /// spent (`quota_header`), which waiting does not fix.
    pub fn quota_exhausted(&self, headers: &reqwest::header::HeaderMap) -> bool {
        self.quota_header
            .as_deref()
            .is_some_and(|name| headers.contains_key(name))
    }
}

/// A Tab suggestion's reply is cut at 64 KiB of stream (`preview_text`).
/// Confirmed by the maintainer, Nov 30, 2026.
pub(crate) const PREVIEW_STREAM_BYTES: usize = 64 * 1024;
/// A Tab suggestion asks for at most 768 output tokens, and no cap on a
/// ChatGPT seat, which takes none (`preview_text`). Confirmed by the maintainer, Nov 30, 2026.
pub(crate) const PREVIEW_OUTPUT_TOKENS: u32 = 768;

pub fn request_header(
    value: &str,
) -> Result<(reqwest::header::HeaderName, reqwest::header::HeaderValue)> {
    let (name, value) = value
        .split_once(':')
        .context("request header must use 'name: value'")?;
    let name = reqwest::header::HeaderName::from_bytes(name.trim().as_bytes())
        .context("invalid request header name")?;
    let value = reqwest::header::HeaderValue::from_str(value.trim())
        .context("invalid request header value")?;
    Ok((name, value))
}

#[derive(Clone, Debug, Serialize)]
pub struct Request {
    pub model: String,
    pub instructions: String,
    pub input: Vec<Item>,
    pub tools: Vec<Value>,
    pub effort: Option<String>,
    /// The thread's cache routing key for OpenAI. Meta shares an app-level key.
    pub thread: Option<String>,
    /// Send `tools` for the cached prefix but forbid calling them, as a
    /// compaction summary does.
    #[serde(default)]
    pub tools_read_only: bool,
    /// When `tools_read_only` is set, force `"tool_choice": "none"` even on a
    /// dialect with `preserve_tool_choice_on_compaction` (for example on a
    /// fallback retry after a summary call unexpectedly returned tool calls).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force_tools_none: bool,
    /// The provider-hosted web search to offer, while it is enabled.
    #[serde(default)]
    pub web_search: Option<crate::HostedSearch>,
}

/// One entry of an endpoint's `GET /models`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelEntry {
    pub id: String,
    pub owned_by: Option<String>,
    pub chat: ChatCapabilities,
    /// The most bytes a request to this list's server may have
    /// (`MAX_REQUEST_BYTES_HEADER`).
    pub max_request_bytes: Option<u64>,
    /// Whether this list's server takes request bodies compressed with zstd
    /// (`REQUEST_ENCODING_HEADER`).
    pub accepts_zstd: bool,
    /// Whether this list's server supports internal stateful `/v1/responses`
    /// (`STATEFUL_RESPONSES_HEADER`: `v1`).
    pub accepts_stateful_responses: bool,
    /// How the signed-in account gets the model, from a service that says;
    /// `Some(None)` where it says so in a way this build cannot read.
    pub offer: Option<Option<ModelOffer>>,
    /// Whether the server's `GET /models` entry asks River Pilot to prefer its
    /// own `web_search` function tool for this model when a session offers it,
    /// rather than provider-hosted search.
    pub prefers_search_tool: bool,
}

/// How an account gets one listed model, in its service's own terms: a
/// promotion it is under and how its use is paid for. Display only.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all(serialize = "camelCase", deserialize = "snake_case"))]
pub struct ModelOffer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer_label: Option<String>,
    #[serde(default)]
    pub requires_trace_sharing: bool,
    pub billing_mode: BillingMode,
    /// Its use costs nothing and counts toward no limit.
    #[serde(default)]
    pub is_free: bool,
    #[serde(default)]
    pub is_promo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promo_ends_at_ms: Option<i64>,
    /// Whether the account's next turn on it would be recorded. A service from
    /// before it said so says nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded: Option<bool>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BillingMode {
    Included,
    /// Included up to the plan's limit, then paid as used.
    IncludedWithPayg,
    Payg,
}

impl ModelOffer {
    /// The offer in `field` of a listing's `model` (`ModelEntry::offer`). One
    /// this build cannot read in full, as with a newer billing mode, is not
    /// read at all: half of one could mislead. It never fails the listing.
    pub(crate) fn from_listing(model: &Value, field: &str) -> Option<Option<Self>> {
        Some(Self::deserialize(model.get(field)?).ok())
    }
}

/// Optional hints from a Chat catalog. Missing metadata is not a refusal.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatCapabilities {
    pub supported: Option<bool>,
    pub tools: Option<bool>,
    pub images: Option<bool>,
    pub context_length: Option<u64>,
    pub efforts: Vec<String>,
}

impl ChatCapabilities {
    pub(crate) fn from_listing(model: &Value) -> Self {
        let contains =
            |list: &Value, name: &str| list.as_array().map(|items| items.iter().any(|v| v == name));
        let length = |value: &Value| value.as_u64().filter(|n| *n > 0);
        let reasoning = &model["reasoning"];
        // The provider lists these highest first. An explicit null allows
        // every effort, unlike a missing field (e.g. automatic routers).
        let efforts = match reasoning.get("supported_efforts") {
            Some(Value::Array(allowed)) => allowed.iter().rev().filter_map(Value::as_str).collect(),
            Some(Value::Null) => vec!["none", "minimal", "low", "medium", "high", "xhigh", "max"],
            _ => vec![],
        };
        let efforts = efforts
            .into_iter()
            .filter(|name| *name != "none" || reasoning["mandatory"] != true)
            .map(str::to_owned)
            .collect();
        Self {
            supported: contains(&model["endpoints"], "/api/v1/chat/completions"),
            tools: contains(&model["supported_parameters"], "tools"),
            images: contains(&model["architecture"]["input_modalities"], "image"),
            context_length: length(&model["context_length"])
                .or_else(|| length(&model["top_provider"]["context_length"])),
            efforts,
        }
    }
}

impl Request {
    pub(crate) fn preview(
        model: &str,
        instructions: &str,
        input: String,
        effort: Option<&str>,
    ) -> Self {
        Self {
            model: model.into(),
            instructions: instructions.into(),
            input: vec![Item::user_text(input)],
            tools: vec![],
            effort: effort.map(str::to_owned),
            thread: None,
            tools_read_only: true,
            force_tools_none: true,
            web_search: None,
        }
    }

    /// Wire `"tool_choice"` value for Responses and Chat Completions.
    pub(crate) fn tool_choice_for(&self, dialect: &Dialect) -> &'static str {
        if self.tools_read_only
            && (self.force_tools_none || !dialect.preserve_tool_choice_on_compaction)
        {
            "none"
        } else {
            "auto"
        }
    }

    /// The Responses body for a server that reads every flag
    /// (`Dialect::full`).
    pub fn body(&self) -> Value {
        self.body_for(&Dialect::full())
    }

    /// The Responses body for a server that reads `dialect`.
    pub fn body_for(&self, dialect: &Dialect) -> Value {
        // Only a server whose dialect hosts web search gets the tool.
        let web_search = self.web_search.as_ref().filter(|_| dialect.hosted_search);
        let mut tools = match web_search {
            Some(_) => crate::hosted_search::without_replaced(&self.tools),
            None => self.tools.clone(),
        };
        let mut include = vec!["reasoning.encrypted_content"];
        if let Some(search) = web_search {
            tools.push(search.openai_tool());
            include.push(crate::hosted_search::OPENAI_SOURCES);
        }
        let mut input = input_items(&self.input, dialect, web_search.is_some());
        let instructions_lead_input =
            !caches_instructions(&self.model) && !self.instructions.is_empty();
        // `instructions` is then left out on every route, as Codex
        // (codex-rs 0.162 and later) leaves it out on the ChatGPT backend.
        if instructions_lead_input {
            input.insert(0, json!(Item::developer_text(self.instructions.clone())));
        }
        let mut body = json!({
            "model": self.model,
            "input": input,
            "tools": tools,
            "tool_choice": self.tool_choice_for(dialect),
            "parallel_tool_calls": true,
            "stream": true,
            "store": false,
            "include": include,
        });
        if !instructions_lead_input {
            body["instructions"] = json!(self.instructions);
        }
        if let Some(effort) = &self.effort {
            body["reasoning"] = json!({"effort": effort, "summary": "auto"});
        }
        if let Some(key) = &dialect.cache_key {
            body["prompt_cache_key"] = json!(key);
        } else if let Some(thread) = &self.thread {
            body["prompt_cache_key"] = json!(thread);
        }
        body
    }

    /// Build a stateful `/v1/responses` body (`store: true`) for endpoints
    /// advertising stateful Responses on non-private threads:
    /// - When `previous_response_id` is `None` (Turn 1 or reset), sends the
    ///   full prefix (`instructions`, `tools`, `input`) with `"store": true`.
    /// - When `previous_response_id` is `Some(prev_id)`, sends ONLY
    ///   `previous_response_id` + `delta_input` (omitting `instructions`,
    ///   `tools`, `tool_choice`, `parallel_tool_calls`, and prior history) so
    ///   the server inherits the stored prefix verbatim.
    pub fn stateful_body_for(
        &self,
        dialect: &Dialect,
        previous_response_id: Option<&str>,
        delta_input: &[Item],
    ) -> Value {
        let Some(prev_id) = previous_response_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            let mut body = self.body_for(dialect);
            body["store"] = json!(true);
            return body;
        };
        let web_search = self.web_search.as_ref().filter(|_| dialect.hosted_search);
        let mut include = vec!["reasoning.encrypted_content"];
        if web_search.is_some() {
            include.push(crate::hosted_search::OPENAI_SOURCES);
        }
        let delta = input_items(delta_input, dialect, web_search.is_some());
        let mut body = json!({
            "model": self.model,
            "previous_response_id": prev_id,
            "input": delta,
            "stream": true,
            "store": true,
            "include": include,
        });
        if let Some(key) = &dialect.cache_key {
            body["prompt_cache_key"] = json!(key);
        } else if let Some(thread) = &self.thread {
            body["prompt_cache_key"] = json!(thread);
        }
        body
    }
}

/// HTTP header carrying `previous_response_id` (ID only, never conversation
/// contents) so the edge classifier can route stateful `/v1/responses`
/// continuations early without buffering large request bodies.
pub const PREVIOUS_RESPONSE_ID_HEADER: &str = "x-previous-response-id";

/// Build the extra HTTP headers for a stateful `/v1/responses` request.
/// Emits `x-previous-response-id` on continuation turns (ID only) and
/// omits it on Turn 1 / full-history resets; the JSON body retains
/// `previous_response_id` via [`Request::stateful_body_for`].
pub fn stateful_headers_for(previous_response_id: Option<&str>) -> Vec<(&'static str, String)> {
    previous_response_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|id| vec![(PREVIOUS_RESPONSE_ID_HEADER, id.to_string())])
        .unwrap_or_default()
}

/// Returns `true` when a failed stateful `/v1/responses` call reported
/// `previous_response_not_found` (expired/evicted/off-cell), signaling that
/// the caller should clear `previous_response_id` and retry once with the
/// full local conversation payload.
pub fn is_previous_response_not_found(status: reqwest::StatusCode, body: &str) -> bool {
    if !matches!(
        status,
        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::BAD_REQUEST
    ) {
        return false;
    }
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["code"].as_str().map(str::to_owned))
        .as_deref()
        == Some("previous_response_not_found")
}

fn supports_reasoning_effort(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    // GPT-3.5 / GPT-4 family models (e.g. gpt-4o-mini, gpt-4.1-mini, gpt-4.1-nano)
    // are non-reasoning models and reject the `reasoning` parameter on Responses.
    let Some(rest) = lower.strip_prefix("gpt-") else {
        return true;
    };
    !matches!(rest.as_bytes().first(), Some(b'3' | b'4'))
}

/// Whether the server reads a request's top-level `instructions` from the
/// prompt cache for `model`. From GPT-6.2 on, OpenAI's Responses API appends
/// them after `input` and bills them uncached on every request, so the
/// system prompt must lead `input` as a developer message to be cached.
///
/// The rule follows the model, not the provider: a `gpt-<major>.<minor>`
/// model is OpenAI's wherever it is served, so it reaches OpenAI's API, the
/// ChatGPT seat and a gateway that relays OpenAI's models under their own
/// names alike. Every other model, `gpt-oss` included, keeps `instructions`.
fn caches_instructions(model: &str) -> bool {
    let Some(version) = model
        .strip_prefix("gpt-")
        .and_then(|rest| rest.split('-').next())
    else {
        return true;
    };
    let mut parts = version.split('.');
    let Some(Ok(major)) = parts.next().map(str::parse::<u32>) else {
        return true;
    };
    let minor = match parts.next().map(str::parse::<u32>) {
        None => 0,
        Some(Ok(minor)) => minor,
        Some(Err(_)) => return true,
    };
    (major, minor) < (6, 2)
}

/// A call's first output fills its `function_call_output` slot. A later one
/// is its result arriving after the model saw the running placeholder in that
/// slot. It is appended, never swapped in, so every earlier request stays a
/// prefix of this one and the provider's prompt cache still matches it. A
/// dialect with `late_tool_outputs = "tool"` takes it as a second tool
/// message, which keeps the turn's reasoning; the others take it as a user
/// message.
/// Hosted-tool records (`Item::Other`) go only back to a server that hosts
/// the tool, and only while its web search is offered: another server, or
/// the same one without the tool, rejects them.
pub(crate) fn input_items(items: &[Item], dialect: &Dialect, web_search: bool) -> Vec<Value> {
    let calls: HashMap<&str, &FunctionCall> = items
        .iter()
        .filter_map(|item| match item {
            Item::FunctionCall(call) => Some((call.call_id.as_str(), call)),
            _ => None,
        })
        .collect();
    let mut answered: HashSet<&str> = HashSet::new();
    let mut input: Vec<Value> = items
        .iter()
        .filter_map(|item| {
            if let Item::Other(other) = item
                && !(web_search && crate::hosted_search::belongs_to(other, "openai"))
                && crate::hosted_search::is_hosted(other)
            {
                return None;
            }
            if let Item::FunctionCallOutput(output) = item
                && !answered.insert(output.call_id.as_str())
                && dialect.late_tool_outputs == LateToolOutputs::User
            {
                let call = calls.get(output.call_id.as_str()).copied();
                return Some(json!(Item::user_text(output.late_text(call))));
            }
            if let Item::Reasoning(reasoning) = item {
                return replayed_reasoning(
                    reasoning,
                    &dialect.reasoning_source(),
                    dialect.reasoning_text,
                );
            }
            let mut value = json!(item);
            if matches!(item, Item::Message(_) | Item::FunctionCall(_))
                && let Some(object) = value.as_object_mut()
            {
                object.remove("id");
                object.remove("native_step");
            }
            if !dialect.cache_breakpoints {
                strip_breakpoint(&mut value);
            }
            if matches!(item, Item::Message(_)) {
                strip_internal_content_fields(&mut value);
                outgoing_annotations(&mut value, dialect.annotations);
                if dialect.inline_developer_as_user
                    && matches!(
                        item,
                        Item::Message(message)
                            if matches!(message.role, Role::Developer | Role::System)
                    )
                    && let Some(object) = value.as_object_mut()
                {
                    object.insert("role".to_owned(), json!("user"));
                }
            }
            if matches!(item, Item::FunctionCallOutput(_))
                && let Some(object) = value.as_object_mut()
            {
                object.remove("is_error");
                object.remove("capture");
                object.remove("exit_code");
            }
            Some(value)
        })
        .collect();
    if dialect.message_phases {
        let mut pending_reasoning = false;
        let mut index = 0;
        while index < input.len() {
            match input[index]["type"].as_str() {
                Some("reasoning") => pending_reasoning = true,
                Some("function_call") => pending_reasoning = false,
                Some("message") if input[index]["role"] == "assistant" => {
                    pending_reasoning = false;
                    if input[index + 1..]
                        .iter()
                        .find(|item| item["type"] != "reasoning")
                        .is_some_and(|item| item["type"] == "function_call")
                    {
                        input[index]["phase"] = json!("commentary");
                    }
                }
                Some("message") if pending_reasoning => {
                    input.insert(
                        index,
                        json!({
                            "type":"message", "role":"assistant",
                            "content":[{"type":"output_text", "text":"(no visible output)"}]
                        }),
                    );
                    pending_reasoning = false;
                    index += 1;
                }
                _ => {}
            }
            index += 1;
        }
    }
    input
}

/// Annotations are kept for display. Only a dialect with `annotations` takes
/// them back, and only the `url_citation` shape with text offsets: Messages
/// citations converted for display carry none.
fn outgoing_annotations(item: &mut Value, annotations_allowed: bool) {
    let Some(content) = item.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    for part in content.iter_mut().filter_map(Value::as_object_mut) {
        let Some(Value::Array(annotations)) = part.get_mut("annotations") else {
            continue;
        };
        if annotations_allowed {
            annotations.retain(|annotation| {
                annotation["start_index"].is_u64() && annotation["end_index"].is_u64()
            });
        } else {
            annotations.clear();
        }
        if annotations.is_empty() {
            part.remove("annotations");
        }
    }
}

const BREAKPOINT: &str = "prompt_cache_breakpoint";

/// Whether a raw stream event starts the response's first output item, for
/// call timing: a Responses item, a Messages content block (thinking
/// included), an Interactions step, or a Chat Completions chunk with output.
pub fn starts_item(payload: &Value) -> bool {
    let kind = payload["type"]
        .as_str()
        .or_else(|| payload["event_type"].as_str());
    if payload["object"] == crate::chat::CHUNK {
        let delta = &payload["choices"][0]["delta"];
        return ["content", "reasoning_content", "reasoning"]
            .iter()
            .any(|key| delta[key].as_str().is_some_and(|text| !text.is_empty()))
            || delta["tool_calls"]
                .as_array()
                .is_some_and(|calls| !calls.is_empty());
    }
    matches!(
        kind,
        Some("response.output_item.added" | "content_block_start" | "step.start")
    )
}

/// Whether a streamed `ItemAdded` starts visible model output (a tool call
/// or displayable hosted tool record; empty assistant messages wait for
/// `TextDelta`, and hidden/unknown `Item::Other` records are ignored).
pub fn is_visible_added(item: &Item) -> bool {
    match item {
        Item::FunctionCall(_) => true,
        Item::Other(other) => crate::hosted_search::is_visible_hosted_tool(other),
        _ => false,
    }
}

/// Whether a completed `ItemDone` carries visible model output (fallback for
/// responses that emit assistant text or displayable tool calls without
/// streaming deltas).
pub fn is_visible_done(item: &Item) -> bool {
    match item {
        Item::FunctionCall(_) => true,
        Item::Other(other) => crate::hosted_search::is_visible_hosted_tool(other),
        Item::Message(message) if message.role == Role::Assistant => {
            item.assistant_text().is_some_and(|text| !text.is_empty())
        }
        _ => false,
    }
}

fn strip_breakpoint(item: &mut Value) {
    if let Some(content) = item.get_mut("content").and_then(Value::as_array_mut) {
        for part in content {
            if let Some(part) = part.as_object_mut() {
                part.remove(BREAKPOINT);
            }
        }
    }
}

fn strip_internal_content_fields(item: &mut Value) {
    if let Some(content) = item.get_mut("content").and_then(Value::as_array_mut) {
        for part in content {
            if let Some(part) = part.as_object_mut() {
                part.remove("attached_video");
                part.remove("attached_pdf");
            }
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct Usage {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_output_tokens: u64,
    pub total_tokens: u64,
    /// Provider-hosted web searches the response ran, as the provider
    /// counts (and bills) them: OpenAI's `tool_usage.web_search.num_requests`,
    /// which leaves out page opens, and Anthropic's
    /// `usage.server_tool_use.web_search_requests`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub web_search_requests: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl Usage {
    /// A Responses API response's usage, with the hosted searches it
    /// reports beside `usage` in `tool_usage`.
    pub fn of_response(response: &Value) -> Self {
        Self {
            web_search_requests: response["tool_usage"]["web_search"]["num_requests"]
                .as_u64()
                .unwrap_or(0),
            ..Self::from_response(&response["usage"])
        }
    }

    pub fn from_response(usage: &Value) -> Self {
        Self {
            input_tokens: usage["input_tokens"].as_u64().unwrap_or(0),
            cached_input_tokens: usage["input_tokens_details"]["cached_tokens"]
                .as_u64()
                .unwrap_or(0),
            output_tokens: usage["output_tokens"].as_u64().unwrap_or(0),
            reasoning_output_tokens: usage["output_tokens_details"]["reasoning_tokens"]
                .as_u64()
                .unwrap_or(0),
            total_tokens: usage["total_tokens"].as_u64().unwrap_or(0),
            cache_creation_input_tokens: 0,
            web_search_requests: 0,
        }
    }
}

/// How a provider reaches the model: directly at a vendor API, through a
/// multi-vendor gateway/relay, or on a local server.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum RouteKind {
    Direct,
    Gateway,
    Local,
}

/// Where one answered model request went and what identified it on the
/// wire: the facts that decide which provider cache it can hit. A ChatGPT
/// seat and the company API key keep separate caches.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Routing {
    pub base_url: String,
    /// The `model` the request body named. `None` on records from builds
    /// that did not record it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The reasoning effort the request body carried, across wire APIs
    /// (`reasoning.effort`, `output_config.effort`,
    /// `generation_config.thinking_level`, or `reasoning_effort`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The provider group id (`provider::group_leads`) that served the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The display name of `provider` at call time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_name: Option<String>,
    /// Whether the provider reached the model directly, through a gateway, or
    /// on a local server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<RouteKind>,
    /// `Credential::label` of the endpoint's credential.
    pub auth: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_response_id: Option<String>,
    /// Response headers that identify the upstream account and request,
    /// passed through by the gateway: `openai-*`, `anthropic-*`, `x-codex-*`,
    /// `x-gateway-*` and request ids.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Whether the response carried `x-reasoning-included`: the provider's
    /// usage already counts past encrypted reasoning. `None` on records
    /// from builds that did not look.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_included: Option<bool>,
    /// When the winning HTTP attempt was sent (`SystemTime::now()` immediately
    /// before the HTTP send, after credential resolution and any 401 refresh).
    /// Carried transiently on `StreamEvent::Answered` and moved onto
    /// `RuntimeEvent::Call::attempt_requested_at`; never serialized here.
    #[serde(skip)]
    pub sent_at: Option<SystemTime>,
    /// Number of rejected-credential resends that preceded this answered HTTP
    /// response inside `Authorizer`. Carried transiently on
    /// `StreamEvent::Answered` and folded into `RuntimeEvent::Call::attempts`;
    /// never serialized here.
    #[serde(skip)]
    pub auth_resends: u32,
    /// Reasoning-replay policy the winning HTTP attempt actually serialized
    /// with. Carried transiently on `StreamEvent::Answered` for calibration;
    /// never serialized here.
    #[serde(skip)]
    pub reasoning_replay: Option<crate::compaction::ReasoningReplay>,
}

impl Routing {
    pub fn observe(
        endpoint: &Endpoint,
        body: &Value,
        headers: &reqwest::header::HeaderMap,
    ) -> Self {
        let text = |key: &str| body[key].as_str().map(str::to_owned);
        let effort = body["reasoning"]["effort"]
            .as_str()
            .or_else(|| body["output_config"]["effort"].as_str())
            .or_else(|| body["generation_config"]["thinking_level"].as_str())
            .or_else(|| body["reasoning_effort"].as_str())
            .filter(|effort| !effort.is_empty())
            .map(str::to_owned);
        Self {
            base_url: endpoint.base_url.clone(),
            model: text("model"),
            effort,
            provider: None,
            provider_name: None,
            route: None,
            auth: endpoint.credential.label(),
            prompt_cache_key: text("prompt_cache_key"),
            previous_response_id: text("previous_response_id")
                .or_else(|| text("previous_interaction_id")),
            headers: headers
                .iter()
                .filter(|(name, _)| {
                    let name = name.as_str();
                    ["openai-", "anthropic-", "x-codex-", "x-gateway-"]
                        .iter()
                        .any(|prefix| name.starts_with(prefix))
                        || matches!(name, "x-request-id" | "request-id")
                })
                .filter_map(|(name, value)| {
                    Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
                })
                .collect(),
            reasoning_included: Some(headers.contains_key("x-reasoning-included")),
            sent_at: None,
            auth_resends: 0,
            reasoning_replay: None,
        }
    }

    pub fn with_sent_at(self, sent_at: SystemTime) -> Self {
        self.with_attempt(sent_at, 0)
    }

    pub fn with_attempt(mut self, sent_at: SystemTime, auth_resends: u32) -> Self {
        self.sent_at = Some(sent_at);
        self.auth_resends = auth_resends;
        self
    }

    pub fn with_reasoning_replay(mut self, replay: crate::compaction::ReasoningReplay) -> Self {
        self.reasoning_replay = Some(replay);
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum StreamEvent {
    Retry {
        retry: Option<Retry>,
        discard: bool,
    },
    /// The endpoint accepted a request attempt and began its response.
    Answered(Routing),
    ItemAdded(Item),
    TextDelta {
        item_id: String,
        delta: String,
    },
    ReasoningDelta {
        item_id: String,
        delta: String,
    },
    ArgumentsDelta {
        item_id: String,
        delta: String,
    },
    ItemDone(Item),
    Completed {
        usage: Usage,
        response_id: String,
    },
    Failed(String),
    Raw(Value),
    /// The images, by `images::image_key`, that the request about to be sent
    /// carries as notes because they cannot be read. The coordinator tells the
    /// user of them once the request is answered.
    ImagesLeftOut(Vec<u64>),
}

pub type EventSink = mpsc::Sender<StreamEvent>;

pub trait ResponsesClient: Send + Sync {
    fn stream<'a>(
        &'a self,
        request: &'a Request,
        sink: EventSink,
    ) -> Pin<Box<dyn Future<Output = Result<Completion>> + Send + 'a>>;

    /// Whether this client omits `Request::tools` when `Request::tools_read_only`
    /// is set (for example Gemini's Interactions API).
    fn omits_tools_on_read_only(&self, _model: &str) -> bool {
        false
    }

    /// How this client replays `Item::Reasoning` for `model`, so context
    /// breakdowns and compaction estimates count only reasoning sent back.
    fn reasoning_replay(&self, _model: &str) -> crate::compaction::ReasoningReplay {
        crate::compaction::ReasoningReplay::All
    }
}

/// The Responses wire payload for `reasoning` under `source` and
/// `reasoning_text`, or `None` when the item is not sent back.
pub(crate) fn replayed_reasoning(
    reasoning: &crate::item::Reasoning,
    source: &ReasoningSource,
    reasoning_text: bool,
) -> Option<Value> {
    if reasoning.source() != *source {
        return None;
    }
    let mut value = json!(reasoning);
    let object = value.as_object_mut().unwrap();
    object.remove("source");
    object.remove("native_step");
    if !reasoning_text {
        object.remove("content");
    }
    Some(value)
}

#[derive(Clone, Debug, Default)]
pub struct Completion {
    pub items: Vec<Item>,
    pub usage: Usage,
    pub response_id: String,
    /// The response stopped at the output token limit. `items` holds what was
    /// written before the cut, and a function call cut off mid-input carries
    /// arguments that are not valid JSON.
    pub truncated: bool,
    /// The provider paused a long server-side tool turn (Anthropic
    /// `pause_turn`); the next request resumes it with no new input.
    pub paused: bool,
    /// Whose sign-in the provider answered, if a client that routes requests
    /// set it. The answer's tool calls carry it (`Host::call_on_account`).
    pub account: Option<SignedIn>,
}

/// An account at one of its sign-ins: another user may sign in to it later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedIn {
    pub account: String,
    pub sign_in: u64,
}

impl Completion {
    /// Only a complete, single assistant reply can become an editable suggestion.
    pub(crate) fn preview_text(self) -> Option<String> {
        if self.truncated || self.paused {
            return None;
        }
        let mut visible = self
            .items
            .into_iter()
            .filter(|item| !matches!(item, Item::Reasoning(_)));
        let text = visible.next()?.assistant_text()?;
        visible.next().is_none().then_some(text)
    }
}

/// How a client retries one request. `idle_timeout` bounds a silence between
/// substantive stream events; `thinking_timeout` bounds silence while a
/// reasoning or thought item is open (providers buffer hidden thinking tokens
/// server-side between coarse summary chunks); `first_event_timeout` bounds
/// the wait for the first substantive stream event (and response headers on
/// Responses, Messages, and Chat Completions); `first_byte_timeout` bounds
/// the wait for response headers where the provider sends none until the
/// model starts answering.
/// `attempts` bounds retries of an answered request (HTTP 5xx, a stream
/// that broke mid-response);
/// `unreachable_window` bounds the monotonic time spent retrying a request
/// the model never received (DNS, connect, TLS, HTTP 408, and a 503 that the
/// service sent before any answer), and `rate_limit_window` the time spent waiting out rate limits
/// and provider overload (HTTP 429 and 529), never ending before the outage
/// window of an outage the same request met. Monotonic time stops while the
/// host sleeps. A zero `unreachable_window` retries an unanswered request
/// like an answered one.
#[derive(Clone, Debug, PartialEq)]
pub struct RetryPolicy {
    pub attempts: u32,
    pub base_delay: Duration,
    pub idle_timeout: Duration,
    pub thinking_timeout: Duration,
    pub first_event_timeout: Duration,
    pub first_byte_timeout: Duration,
    pub unreachable_window: Duration,
    pub rate_limit_window: Duration,
}

/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24): a request to a provider that keeps failing ends with an error
/// instead of retrying for ever.
impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            attempts: 4,
            base_delay: Duration::from_millis(500),
            idle_timeout: Duration::from_secs(120),
            thinking_timeout: Duration::from_secs(420),
            first_event_timeout: Duration::from_secs(420),
            first_byte_timeout: Duration::from_secs(600),
            unreachable_window: Duration::from_secs(600),
            rate_limit_window: Duration::from_secs(600),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamPhase {
    FirstEvent,
    Thinking,
    Idle,
}

impl RetryPolicy {
    pub(crate) fn stream_timeout(&self, phase: StreamPhase) -> Duration {
        match phase {
            StreamPhase::FirstEvent => self.first_event_timeout,
            StreamPhase::Thinking => self.thinking_timeout,
            StreamPhase::Idle => self.idle_timeout,
        }
    }

    /// The deadline after a keepalive: at least `idle_timeout` from now, never
    /// past `last_event_at` plus the request's longest silence, so a stream of
    /// keepalives alone still ends.
    pub(crate) fn keepalive_deadline(
        &self,
        deadline: tokio::time::Instant,
        last_event_at: tokio::time::Instant,
    ) -> tokio::time::Instant {
        (tokio::time::Instant::now() + self.idle_timeout)
            .max(deadline)
            .min(last_event_at + self.max_silence())
    }

    /// The longest silence any phase of a request tolerates.
    pub(crate) fn max_silence(&self) -> Duration {
        self.first_byte_timeout
            .max(self.first_event_timeout)
            .max(self.thinking_timeout)
            .max(self.idle_timeout)
    }

    pub(crate) fn stream_timeout_error(&self, prefix: &str, phase: StreamPhase) -> RequestError {
        let message = match phase {
            StreamPhase::FirstEvent => format!(
                "{prefix}stream timed out waiting {:?} for first stream event",
                self.first_event_timeout
            ),
            StreamPhase::Thinking => format!(
                "{prefix}stream idle for {:?} while thinking",
                self.thinking_timeout
            ),
            StreamPhase::Idle => format!(
                "{prefix}stream idle for {:?} with no model events",
                self.idle_timeout
            ),
        };
        RequestError::Retryable {
            message,
            after: None,
        }
    }
}

/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24): retries stay frequent enough to recover soon after the provider
/// does.
pub const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// The longest a server's `Retry-After` on a retryable answer is waited
/// out; a longer one ends the request instead.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24): a provider that asks for a longer pause ends the request with
/// an error instead of a silent wait.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(600);

/// The longest server deadline the threads waiting out an outage share: a
/// day, the longest outage window a turn can have (`connectRetryMinutes` is
/// held to it), so a longer deadline holds every turn back just as fully,
/// and the clock's arithmetic cannot overflow.
const MAX_SHARED_DEADLINE: Duration = Duration::from_secs(24 * 3600);

#[derive(Clone, Debug, PartialEq)]
pub struct Retry {
    pub attempt: u32,
    /// Zero while the endpoint is unreachable or rate limited: a window, not
    /// a count, bounds those retries.
    pub max_attempts: u32,
    pub delay: Duration,
    pub reason: String,
    pub unreachable_since: Option<SystemTime>,
    pub rate_limited_since: Option<SystemTime>,
    /// Display name of the provider being retried, when known.
    pub provider: Option<String>,
    /// Model being retried, when known.
    pub model: Option<String>,
    /// Whether a rate limit or busy wait is scoped to this account, one model,
    /// or the service.
    pub busy_scope: Option<BusyScope>,
}

/// An endpoint that never answered for the whole `unreachable_window`.
#[derive(Clone, Debug, PartialEq)]
pub struct Outage {
    pub base_url: String,
    pub since: SystemTime,
    pub attempts: u32,
}

#[derive(Debug)]
pub enum RequestError {
    ContextLimit(String),
    /// The request was not sent: its body has `size` bytes and the service
    /// takes at most `limit` (`Dialect::max_request_bytes`).
    OverSizeLimit {
        size: u64,
        limit: u64,
    },
    /// Only the coordinator can retry this with up-to-date inputs.
    EmptyReasoningBurst {
        count: usize,
        elapsed: Duration,
        unsafe_to_replay: bool,
    },
    Exhausted {
        message: String,
        attempts: u32,
        outage: Option<Outage>,
        /// How long the request waited out rate limits before giving up.
        rate_limited_for: Option<Duration>,
    },
    Terminal(String),
    /// The endpoint rejected one optional request parameter by name; the
    /// request is valid without it.
    UnsupportedParameter {
        param: String,
        message: String,
    },
    Retryable {
        message: String,
        after: Option<Duration>,
    },
    /// The provider refused for now: a rate limit, concurrency cap, or service
    /// overload (HTTP 429, 529, or a 503 `busy` that may not be repeated).
    /// Retried within `rate_limit_window`, not the attempt budget.
    RateLimited {
        message: String,
        after: Option<Duration>,
        scope: BusyScope,
    },
    /// The service reported inference is temporarily paused (`service_paused`):
    /// final for this request, never retried, and suppresses hammering across
    /// concurrent threads during the shared cooldown.
    Paused {
        message: String,
        refusal_generation: Option<u64>,
    },
    /// The connection could not be established, an HTTP 408 said the
    /// request did not arrive in time, or the service answered 503
    /// (`unavailable`) before any answer: the model never got the
    /// request, so it is retried for as long as `unreachable_window`,
    /// honouring `after`.
    Unreachable {
        message: String,
        base_url: String,
        after: Option<Duration>,
        unavailable: bool,
    },
    /// The service refused the account itself (`REFUSALS`): final until
    /// someone changes the account's access. `message` is the service's
    /// own words, empty when it gave none, and `url` the page it links to
    /// about the refusal, if any.
    Refused {
        code: String,
        message: String,
        url: Option<String>,
        refusal_generation: Option<u64>,
    },
}

/// The refusals a service that answers in the service error shape
/// (`service_error`) gives an account it will not serve: not on its access
/// list, its access could not be confirmed, blocked, not sharing the data
/// the service requires of it (the provider's data-sharing consent, which
/// the user may turn on), or not yet agreed to terms at the refusal's
/// `url`. None is retried or refreshed.
pub const REFUSALS: [&str; 7] = [
    "not_allowed",
    "staff_check_failed",
    "blocked",
    CLIENT_REQUIRED,
    SHARING_REQUIRED,
    TRACE_SHARING_REQUIRED,
    TERMS_REQUIRED,
];

/// The refusal when the service rejects this client build and asks the user to
/// update River Pilot.
pub const CLIENT_REQUIRED: &str = "client_required";

/// The refusal of an account that does not share the data its provider
/// requires: final until the user turns on that provider's data sharing.
pub const SHARING_REQUIRED: &str = "sharing_required";
/// Earlier services use this code for the same refusal, without a link.
pub const TRACE_SHARING_REQUIRED: &str = "trace_sharing_required";

/// The refusal of an account that has not agreed to its provider's terms:
/// final until the user accepts them on the page the refusal's `url` names.
pub const TERMS_REQUIRED: &str = "terms_required";

/// The service error code when shared capacity is exhausted for the period.
pub const CAPACITY_EXHAUSTED: &str = "capacity_exhausted";

/// The service error code when inference is temporarily paused by operators.
pub const SERVICE_PAUSED: &str = "service_paused";

/// The service error code when a request body exceeds the server's size limit.
pub const REQUEST_TOO_LARGE: &str = "request_too_large";

/// Plain user-facing error when a request is still too large after recovery.
pub const REQUEST_TOO_LARGE_MESSAGE: &str = "This request is too large for the model service. Remove large images or attachments, compact the conversation, or start a new thread.";

/// The code of a refusal `usage_refusal` recognized.
pub const USAGE_REFUSAL: &str = "usage";

/// A refusal body whose `error.message` holds one of the dialect's
/// `usage_refusals`, in any case: the account's paid usage is spent or not
/// enabled. Final, with the server's own message, which says what to do.
pub fn usage_refusal(dialect: &Dialect, text: &str) -> Option<RequestError> {
    if dialect.usage_refusals.is_empty() {
        return None;
    }
    let body: Value = serde_json::from_str(text).ok()?;
    usage_refused(dialect, body["error"]["message"].as_str()?)
}

/// `usage_refusal` for an error the server streamed after accepting the
/// request: an event whose `error.message` or `response.error.message` is
/// one.
pub fn streamed_usage_refusal(dialect: &Dialect, event: &Value) -> Option<RequestError> {
    if dialect.usage_refusals.is_empty() {
        return None;
    }
    [
        &event["error"]["message"],
        &event["response"]["error"]["message"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .find_map(|message| usage_refused(dialect, message))
}

fn usage_refused(dialect: &Dialect, message: &str) -> Option<RequestError> {
    let message = message.trim();
    let lower = message.to_lowercase();
    dialect
        .usage_refusals
        .iter()
        .any(|phrase| !phrase.is_empty() && lower.contains(&phrase.to_lowercase()))
        .then(|| RequestError::Refused {
            code: USAGE_REFUSAL.to_owned(),
            message: message.to_owned(),
            url: None,
            refusal_generation: None,
        })
}

/// Classifies a refusal in the service error shape, `{"error": {"code",
/// "message", "retryable", "retry_after_seconds"}}`, from any provider: a
/// body whose `error` has a string `code` and a boolean `retryable` says
/// itself whether trying again can help, which every client honours before
/// it falls back to the status. `None` for a body in any other shape (such
/// as OpenAI's, Anthropic's or Google's own, which carry no `retryable`),
/// and for a 401, which the credential's driver decides. A spent quota
/// (`quota_exhausted`, or another quota code) is final, even on a 429 the
/// body calls retryable. An HTTP 413 or `request_too_large` refusal maps to
/// `ContextLimit` so the coordinator can compact or fall back before failing.
/// `after` is the response's `Retry-After`, which wins over the body's.
///
/// The service's own `message` is written for people, so every error but a
/// refusal leads with it, a blank line ahead of `message`'s detail (the
/// request, its status and the body): a turn that fails on it, at once or
/// once its retries run out, says what the service said first.
pub fn service_error(
    status: reqwest::StatusCode,
    text: &str,
    message: String,
    after: Option<Duration>,
) -> Option<RequestError> {
    let body: Value = serde_json::from_str(text).ok()?;
    let error = body.get("error")?;
    let code = error["code"].as_str()?;
    let retryable = error["retryable"].as_bool()?;
    let said = error["message"].as_str().map(str::trim).unwrap_or_default();
    if code == SERVICE_PAUSED {
        return Some(RequestError::Paused {
            message: said.to_owned(),
            refusal_generation: None,
        });
    }
    if REFUSALS.contains(&code)
        || (status == reqwest::StatusCode::FORBIDDEN
            && !retryable
            && !quota_code(code)
            && code != CAPACITY_EXHAUSTED)
    {
        return Some(RequestError::Refused {
            code: code.to_owned(),
            message: said.to_owned(),
            url: error["url"]
                .as_str()
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .map(str::to_owned),
            refusal_generation: None,
        });
    }
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return None;
    }
    if status == reqwest::StatusCode::PAYLOAD_TOO_LARGE || code == REQUEST_TOO_LARGE {
        warn!(
            status = status.as_u16(),
            code,
            detail = %message,
            "model service rejected request as too large"
        );
        return Some(RequestError::ContextLimit(
            REQUEST_TOO_LARGE_MESSAGE.to_owned(),
        ));
    }
    let message = if said.is_empty() {
        message
    } else {
        format!("{said}\n\n{message}")
    };
    if quota_code(code) {
        return Some(RequestError::Terminal(message));
    }
    let after = after.or_else(|| {
        error["retry_after_seconds"]
            .as_u64()
            .map(Duration::from_secs)
    });
    Some(if !retryable {
        RequestError::Terminal(message)
    } else if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let scope = match code {
            "capacity_busy" => BusyScope::Service,
            "rate_limited" | "account_rate_limit_exceeded" => BusyScope::Account,
            _ => BusyScope::Model,
        };
        RequestError::RateLimited {
            message,
            after,
            scope,
        }
    } else if status == reqwest::StatusCode::SERVICE_UNAVAILABLE && code == "busy" {
        RequestError::RateLimited {
            message,
            after,
            scope: BusyScope::Service,
        }
    } else {
        RequestError::Retryable { message, after }
    })
}

impl RequestError {
    /// Whether the request was more than the service takes, in tokens or in
    /// bytes, which a shorter conversation can fix.
    pub(crate) fn over_limit(&self) -> bool {
        matches!(self, Self::ContextLimit(_)) || self.over_size_limit()
    }

    /// `over_limit`, by its size in bytes: refused with a 413, or not sent.
    pub(crate) fn over_size_limit(&self) -> bool {
        match self {
            Self::ContextLimit(message) => message == REQUEST_TOO_LARGE_MESSAGE,
            Self::OverSizeLimit { .. } => true,
            _ => false,
        }
    }

    /// Classifies an HTTP failure status, with the response's `body`, after
    /// the client's API-specific checks. A 408 is a transport failure,
    /// retried within the unreachable window, so a 408 for an upload a
    /// sleeping host left unfinished does not spend the answered-retry budget. A
    /// 404 with no body is a route the server does not serve yet, as a
    /// service rolling out a new route answers from a server that predates
    /// it: retried like a server error, and said so, rather than taken for
    /// a provider that is set up wrong. A 413 is a context too large to
    /// send. A 429 rate limit and Anthropic's 529 overload are waited out
    /// within the rate-limit window.
    pub(crate) fn from_status(
        status: reqwest::StatusCode,
        body: &str,
        message: String,
        after: Option<Duration>,
        base_url: &str,
    ) -> Self {
        match status.as_u16() {
            // A 502 or 504 says a gateway lost or gave up on a request the
            // model may have: it keeps the answered-retry budget below.
            408 | 503 => Self::Unreachable {
                message,
                base_url: base_url.to_owned(),
                after,
                unavailable: status.as_u16() != 408,
            },
            404 if body.trim().is_empty() => Self::Retryable {
                message: format!(
                    "{} (no body: {base_url} does not serve this route yet; try again shortly)",
                    message.trim_end_matches([':', ' '])
                ),
                after,
            },
            413 => {
                warn!(
                    detail = %message,
                    "model service rejected request as too large"
                );
                Self::ContextLimit(REQUEST_TOO_LARGE_MESSAGE.to_owned())
            }
            429 => {
                let account = serde_json::from_str::<Value>(body)
                    .ok()
                    .is_some_and(|v| v["error"]["code"] == "account_rate_limit_exceeded");
                Self::RateLimited {
                    message,
                    after,
                    scope: if account {
                        BusyScope::Account
                    } else {
                        BusyScope::Model
                    },
                }
            }
            529 => Self::RateLimited {
                message,
                after,
                scope: BusyScope::Service,
            },
            _ if status.is_server_error() => Self::Retryable { message, after },
            _ => Self::Terminal(message),
        }
    }

    pub(crate) fn from_send(error: reqwest::Error, message: String, base_url: &str) -> Self {
        if error.is_builder() {
            Self::Terminal(message)
        } else if error.is_connect() {
            Self::Unreachable {
                message,
                base_url: base_url.to_owned(),
                after: None,
                unavailable: false,
            }
        } else {
            // A connection was established. A timeout or reset here does not
            // establish that the provider never received the request, and must
            // not enter the much longer connectivity-outage retry window.
            let detail = if error.is_timeout() {
                "timed out waiting for response headers; provider acceptance is unknown"
            } else {
                "connection failed before response headers; provider acceptance is unknown"
            };
            Self::Retryable {
                message: format!("{message} ({detail})"),
                after: None,
            }
        }
    }
}

impl RequestError {
    /// A retryable refusal in the service error shape (`service_error`) on
    /// a 503, `busy` or not, says the service is unavailable, as the bare
    /// status does (`from_status`), when the dialect says the 503 may be
    /// repeated (`Dialect::repeatable`): it is waited out for the whole
    /// outage window. One that may not keeps the answered-retry budget, or
    /// the rate-limit window if `busy`, whichever way it was classified.
    pub(crate) fn unavailable(
        self,
        status: reqwest::StatusCode,
        base_url: &str,
        repeatable: bool,
    ) -> Self {
        match self {
            Self::Retryable { message, after } | Self::RateLimited { message, after, .. }
                if status.as_u16() == 503 && repeatable =>
            {
                Self::Unreachable {
                    message,
                    base_url: base_url.to_owned(),
                    after,
                    unavailable: true,
                }
            }
            Self::Unreachable {
                message,
                after,
                unavailable: true,
                ..
            } if !repeatable => Self::Retryable { message, after },
            error => error,
        }
    }
}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exhausted {
                message,
                attempts,
                outage: Some(outage),
                ..
            } => {
                let elapsed = outage.since.elapsed().unwrap_or_default().as_secs();
                write!(
                    f,
                    "{message} (unreachable for {}m{:02}s, {attempts} attempts)",
                    elapsed / 60,
                    elapsed % 60
                )
            }
            Self::Exhausted {
                message,
                attempts,
                rate_limited_for: Some(waited),
                ..
            } => {
                let waited = waited.as_secs();
                write!(
                    f,
                    "{message} (rate limited for {}m{:02}s, {attempts} attempts; send the thread a message to retry)",
                    waited / 60,
                    waited % 60
                )
            }
            Self::Exhausted {
                message, attempts, ..
            } => write!(
                f,
                "{message} (after {attempts} attempts; send the thread a message to retry)"
            ),
            Self::EmptyReasoningBurst { .. } => write!(
                f,
                "The model kept returning empty reasoning items. Send a message to retry."
            ),
            Self::Terminal(message) | Self::ContextLimit(message) => write!(f, "{message}"),
            Self::OverSizeLimit { .. } => write!(f, "{REQUEST_TOO_LARGE_MESSAGE}"),
            Self::Paused { message, .. } if message.is_empty() => {
                write!(f, "Inference is temporarily paused.")
            }
            Self::Paused { message, .. } => write!(f, "{message}"),
            Self::Refused { code, message, .. } if message.is_empty() => write!(f, "{code}"),
            Self::Refused { code, message, .. } => write!(f, "{message} ({code})"),
            Self::Retryable { message, .. }
            | Self::RateLimited { message, .. }
            | Self::Unreachable { message, .. }
            | Self::UnsupportedParameter { message, .. } => {
                write!(f, "{message}")
            }
        }
    }
}

impl std::error::Error for RequestError {}

/// The header that marks a request retried because the service was
/// unavailable or could not be reached: `outage`, or `outage-last` on the
/// try after which the turn gives up. It carries no identifier; a service
/// can count these to see how many apps are waiting out an outage and how
/// many rode it out, which River Pilot itself never reports.
pub const RETRY_HEADER: &str = "x-river-pilot-retry";

/// The header a model list says the server's largest request body in, in
/// bytes. Without it nothing is held back, and a 413 says it.
pub const MAX_REQUEST_BYTES_HEADER: &str = "x-river-pilot-max-request-bytes";

/// The header a model list says the server takes compressed request bodies
/// in: `zstd`. Without it, or with any other value, none is compressed.
pub const REQUEST_ENCODING_HEADER: &str = "x-river-pilot-request-encoding";

/// The header a model list says the server supports internal stateful
/// `/v1/responses` (`store: true`, `previous_response_id`, prefix carry-over).
pub const STATEFUL_RESPONSES_HEADER: &str = "x-river-pilot-stateful-responses";

/// The try being sent: its `RETRY_HEADER` value, the probe it is when it
/// asks for every thread whether a service that was down is back, and what
/// it notifies when `2xx` headers arrive.
struct Attempt {
    mark: Option<&'static str>,
    probe: Option<Arc<Probe>>,
    headers_ok: Arc<Notify>,
}

tokio::task_local! {
    static ATTEMPT: Attempt;
}

/// The `RETRY_HEADER` value for the request being sent, if it retries an
/// outage.
pub(crate) fn retry_mark() -> Option<&'static str> {
    ATTEMPT.try_with(|attempt| attempt.mark).ok().flatten()
}

/// The service answered the request being sent with `status`: if it is a
/// probe, anything but unavailable or busy means the service is back (a busy
/// answer starts the shared wait of a rate limit instead). A `2xx` also
/// tells `with_retries_with`, which records it before the answer streams.
pub(crate) fn observe_answer(status: reqwest::StatusCode) {
    let _ = ATTEMPT.try_with(|attempt| {
        if status.is_success() {
            attempt.headers_ok.notify_one();
        }
        if !matches!(status.as_u16(), 408 | 429 | 502..=504 | 529)
            && let Some(probe) = &attempt.probe
        {
            probe.answered();
        }
    });
}

/// Ends a probe of a model when its try is done with, or dropped by a Stop.
struct Probing<'a>(Option<(&'a SharedBackoff, Arc<Probe>)>, &'a str);

impl Drop for Probing<'_> {
    fn drop(&mut self) {
        if let Some((backoff, probe)) = self.0.take() {
            backoff.end_probe(self.1, &probe);
        }
    }
}

struct Unreachable {
    base_url: String,
    since: SystemTime,
    started: Instant,
    attempts: u32,
}

struct RateLimit {
    since: SystemTime,
    started: Instant,
    attempts: u32,
}

/// How long a rate limit is waited out: `rate_limit_window` from its start,
/// or until the end of the outage window of an outage the request met
/// before or during it, if later, so a rate limit never cuts an outage's
/// wait short.
fn rate_limit_window(
    policy: &RetryPolicy,
    limit: &RateLimit,
    outage: Option<&Unreachable>,
) -> Duration {
    outage.map_or(policy.rate_limit_window, |outage| {
        (outage.started + policy.unreachable_window)
            .saturating_duration_since(limit.started)
            .max(policy.rate_limit_window)
    })
}

pub async fn with_retries<T, F, Fut>(
    policy: &RetryPolicy,
    sink: Option<&EventSink>,
    mut attempt: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, RequestError>>,
{
    with_retries_with(policy, sink, None, None, "", |_| attempt()).await
}

/// Like [`with_retries`], coordinating pause suppression through a shared
/// per-account [`SharedBackoff`] gate, and rate limits and outages of `model`
/// through its waits there, and annotating retry status updates with
/// `provider_name`.
pub async fn with_retries_with<T, F, Fut>(
    policy: &RetryPolicy,
    sink: Option<&EventSink>,
    backoff: Option<&SharedBackoff>,
    provider_name: Option<&str>,
    model: &str,
    mut attempt: F,
) -> Result<T>
where
    F: FnMut(u64) -> Fut,
    Fut: Future<Output = Result<T, RequestError>>,
{
    let attempts = policy.attempts.max(1);
    let mut answered_failures = 0;
    let mut delay = policy.base_delay;
    let mut unreachable: Option<Unreachable> = None;
    // Whether the next try retries an outage, for `RETRY_HEADER`.
    let mut outage_retry = false;
    // Whether a spent outage window already waited its one turn of the
    // shared gate for its last try.
    let mut last_turn_waited = false;
    let mut rate_limit: Option<RateLimit> = None;
    let mut index = 0;
    let provider = provider_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    let model_name = Some(model.trim())
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    let since = |started: Instant| clock::now().saturating_duration_since(started);
    let result = loop {
        let (gate, probe) = backoff.map_or((None, None), |backoff| {
            let (gate, probe) = backoff.begin(model);
            (Some(gate), probe)
        });
        let generation = match gate {
            Some(Gate::Paused {
                message,
                refusal_generation,
            }) => {
                break Err(RequestError::Paused {
                    message,
                    refusal_generation: Some(refusal_generation),
                });
            }
            // Without an outage window (a connection check) nothing waits:
            // it tries at once, or fails at once inside a server's deadline.
            Some(Gate::Wait {
                wave: WaveKind::Down,
                reason,
                ..
            }) if policy.unreachable_window.is_zero() => match backoff {
                Some(backoff) if backoff.asked_to_wait(model) => {
                    break Err(RequestError::Exhausted {
                        message: reason,
                        attempts: index,
                        outage: None,
                        rate_limited_for: None,
                    });
                }
                _ => backoff.map_or(0, SharedBackoff::generation),
            },
            Some(Gate::Wait {
                delay: gate_wait,
                since: began,
                wave: WaveKind::Down,
                reason,
            }) => {
                // Another thread is asking whether the service is back, or the
                // shared wait has not ended. Only the thread the gate lets
                // through sends, so a spent window never adds a request.
                let outage = unreachable.get_or_insert_with(|| Unreachable {
                    base_url: String::new(),
                    since: began,
                    started: clock::now(),
                    attempts: 0,
                });
                outage_retry = true;
                let left = policy
                    .unreachable_window
                    .saturating_sub(since(outage.started));
                let asked = backoff.is_some_and(|backoff| backoff.asked_to_wait(model));
                if left.is_zero() && (last_turn_waited || asked) {
                    // Out of time, and still not let through (or a server
                    // asked everyone to wait longer): give up without
                    // sending. A connection outage hands the thread to the
                    // gateway probe, as a failed last try would.
                    break Err(RequestError::Exhausted {
                        message: reason,
                        attempts: index,
                        outage: backoff.and_then(|backoff| backoff.resume_url(model)).map(
                            |base_url| Outage {
                                base_url,
                                since: outage.since,
                                attempts: outage.attempts,
                            },
                        ),
                        rate_limited_for: None,
                    });
                }
                // Out of time: wait one more turn of the shared gate. If
                // it then lets this thread through, that try is its last.
                let wait = if left.is_zero() {
                    last_turn_waited = true;
                    gate_wait.min(MAX_BACKOFF)
                } else {
                    gate_wait.min(left)
                };
                let retry = Retry {
                    attempt: index + 1,
                    max_attempts: 0,
                    delay: wait,
                    reason,
                    unreachable_since: Some(outage.since),
                    rate_limited_since: None,
                    provider: provider.clone(),
                    model: model_name.clone(),
                    busy_scope: None,
                };
                send_retry(sink, retry, false).await;
                sleep_retry(wait, backoff, true).await;
                continue;
            }
            Some(Gate::Wait {
                delay: gate_wait,
                since,
                wave: WaveKind::Busy(scope),
                reason,
            }) => {
                outage_retry = false;
                let limit = rate_limit.get_or_insert_with(|| RateLimit {
                    since,
                    started: clock::now(),
                    attempts: 0,
                });
                let elapsed = clock::now().saturating_duration_since(limit.started);
                let window = rate_limit_window(policy, limit, unreachable.as_ref());
                if elapsed >= window {
                    break Err(RequestError::Exhausted {
                        message: reason,
                        attempts: index,
                        outage: None,
                        rate_limited_for: Some(elapsed),
                    });
                }
                let wait = gate_wait.min(window - elapsed);
                let retry = Retry {
                    attempt: index + 1,
                    max_attempts: 0,
                    delay: wait,
                    reason: format!(
                        "rate limited, retrying in {}s: {reason}",
                        wait.as_secs_f64().ceil()
                    ),
                    unreachable_since: None,
                    rate_limited_since: Some(limit.since),
                    provider: provider.clone(),
                    model: model_name.clone(),
                    busy_scope: Some(scope),
                };
                send_retry(sink, retry, false).await;
                sleep_retry(wait, backoff, false).await;
                continue;
            }
            Some(Gate::Proceed { generation }) => generation,
            None => 0,
        };
        index += 1;
        // Decided before the try is sent, so the try that says it is the
        // last is the one after which the turn gives up.
        let last = outage_retry
            && unreachable
                .as_ref()
                .is_some_and(|outage| since(outage.started) >= policy.unreachable_window);
        let mark = outage_retry.then_some(if last { "outage-last" } else { "outage" });
        let probing = Probing(backoff.zip(probe.clone()), model);
        let headers_ok = Arc::new(Notify::new());
        let attempt_started = clock::now();
        let sent = ATTEMPT.scope(
            Attempt {
                mark,
                probe,
                headers_ok: headers_ok.clone(),
            },
            attempt(generation),
        );
        let outcome = match backoff {
            Some(backoff) => {
                tokio::pin!(sent);
                tokio::select! {
                    biased;
                    outcome = &mut sent => {
                        if futures_util::FutureExt::now_or_never(headers_ok.notified()).is_some() {
                            backoff.record_headers_ok(model, generation);
                        }
                        outcome
                    }
                    () = headers_ok.notified() => {
                        backoff.record_headers_ok(model, generation);
                        sent.await
                    }
                }
            }
            None => sent.await,
        };
        let error = match outcome {
            Ok(value) => {
                if let Some(backoff) = backoff {
                    backoff.record_success(model, generation);
                    backoff.record_headers_ok(model, generation);
                }
                break Ok(value);
            }
            Err(RequestError::Unreachable { message, after, .. })
                if policy.unreachable_window.is_zero() =>
            {
                RequestError::Retryable { message, after }
            }
            Err(error) => error,
        };
        outage_retry = matches!(error, RequestError::Unreachable { .. });
        let (message, wait, retry) = match error {
            RequestError::Paused { message, .. } => {
                let refusal_generation =
                    backoff.map(|backoff| backoff.record_paused(message.clone()));
                break Err(RequestError::Paused {
                    message,
                    refusal_generation,
                });
            }
            RequestError::Refused {
                code, message, url, ..
            } => {
                let refusal_generation = backoff.map(SharedBackoff::record_refusal);
                break Err(RequestError::Refused {
                    code,
                    message,
                    url,
                    refusal_generation,
                });
            }
            RequestError::Unreachable {
                message,
                base_url,
                after,
                unavailable,
            } => {
                let outage = unreachable.get_or_insert_with(|| Unreachable {
                    base_url: String::new(),
                    since: SystemTime::now(),
                    started: clock::now(),
                    attempts: 0,
                });
                // The sign-in server and the model endpoint share one window;
                // recovery waits for whichever is down as it ends.
                outage.base_url = base_url;
                outage.attempts += 1;
                let elapsed = since(outage.started);
                let left = policy.unreachable_window.saturating_sub(elapsed);
                // Recorded even when this thread gives up, so the others keep
                // the server's whole deadline.
                let shared = backoff.map(|backoff| {
                    let after = after.map(|after| after.min(MAX_SHARED_DEADLINE));
                    backoff.record_outage(
                        model,
                        generation,
                        attempt_started,
                        after,
                        policy.base_delay,
                        message.clone(),
                        (!unavailable).then(|| outage.base_url.clone()),
                    )
                });
                if let Some(RateLimitRecord::Paused {
                    message,
                    refusal_generation,
                }) = shared
                {
                    break Err(RequestError::Paused {
                        message,
                        refusal_generation: Some(refusal_generation),
                    });
                }
                // Past the last try, or asked to wait past the window: never
                // send before a server's deadline.
                if last || after.is_some_and(|after| after > MAX_RETRY_AFTER || after >= left) {
                    // The gateway probe resumes a thread once the endpoint
                    // answers at all; a service that answers 503 does
                    // that while still down, so its thread fails plainly.
                    break Err(RequestError::Exhausted {
                        message,
                        attempts: index,
                        outage: (!unavailable).then(|| Outage {
                            base_url: outage.base_url.clone(),
                            since: outage.since,
                            attempts: outage.attempts,
                        }),
                        rate_limited_for: None,
                    });
                }
                let wait = match shared {
                    Some(RateLimitRecord::Wait { delay, since }) => {
                        outage.since = outage.since.min(since);
                        delay
                    }
                    _ => outage_wait(policy.base_delay, outage.attempts, after),
                }
                .min(left);
                let retry = Retry {
                    attempt: index + 1,
                    max_attempts: 0,
                    delay: wait,
                    reason: message.clone(),
                    unreachable_since: Some(outage.since),
                    rate_limited_since: None,
                    provider: provider.clone(),
                    model: model_name.clone(),
                    busy_scope: None,
                };
                (message, wait, retry)
            }
            RequestError::RateLimited {
                message,
                after,
                scope,
            } => {
                if after.is_some_and(|after| after > MAX_RETRY_AFTER) {
                    break Err(RequestError::Exhausted {
                        message,
                        attempts: index,
                        outage: None,
                        rate_limited_for: Some(
                            rate_limit
                                .as_ref()
                                .map_or(Duration::ZERO, |limit| since(limit.started)),
                        ),
                    });
                }
                let limit = rate_limit.get_or_insert_with(|| RateLimit {
                    since: SystemTime::now(),
                    started: clock::now(),
                    attempts: 0,
                });
                limit.attempts += 1;
                let elapsed = since(limit.started);
                let window = rate_limit_window(policy, limit, unreachable.as_ref());
                if elapsed >= window {
                    break Err(RequestError::Exhausted {
                        message,
                        attempts: index,
                        outage: None,
                        rate_limited_for: Some(elapsed),
                    });
                }
                let (wait, since) = match backoff {
                    Some(backoff) => match backoff.record_rate_limit(
                        model,
                        generation,
                        after,
                        policy.base_delay,
                        scope,
                        message.clone(),
                    ) {
                        RateLimitRecord::Wait { delay, since } => (delay, since),
                        RateLimitRecord::Paused {
                            message,
                            refusal_generation,
                        } => {
                            break Err(RequestError::Paused {
                                message,
                                refusal_generation: Some(refusal_generation),
                            });
                        }
                    },
                    None => (
                        rate_limit_wait(policy.base_delay, limit.attempts, after),
                        limit.since,
                    ),
                };
                let wait = wait.min(window - elapsed);
                let retry = Retry {
                    attempt: index + 1,
                    max_attempts: 0,
                    delay: wait,
                    reason: format!(
                        "rate limited, retrying in {}s: {message}",
                        wait.as_secs_f64().ceil()
                    ),
                    unreachable_since: None,
                    rate_limited_since: Some(since),
                    provider: provider.clone(),
                    model: model_name.clone(),
                    busy_scope: Some(scope),
                };
                (message, wait, retry)
            }
            RequestError::Retryable { message, after } => {
                answered_failures += 1;
                // A server that asks for more time than a turn waits is
                // not asked again early: the turn stops, and the thread
                // retries when it is sent a message.
                if answered_failures >= attempts
                    || after.is_some_and(|after| after > MAX_RETRY_AFTER)
                {
                    break Err(RequestError::Exhausted {
                        message,
                        attempts: index,
                        outage: None,
                        rate_limited_for: None,
                    });
                }
                // A server's own delay is honoured, up to ten minutes; only
                // the generated backoff is held to 30 seconds, with positive
                // jitter so simultaneous mid-stream cuts stagger instead of
                // retrying in lockstep.
                let wait = after.unwrap_or_else(|| {
                    let base = delay.min(Duration::from_secs(30));
                    (base + (base / 2).mul_f64(spread())).min(Duration::from_secs(30))
                });
                delay = delay.saturating_mul(2);
                let retry = Retry {
                    attempt: index + 1,
                    max_attempts: attempts,
                    delay: wait,
                    reason: message.clone(),
                    unreachable_since: None,
                    rate_limited_since: None,
                    provider: provider.clone(),
                    model: model_name.clone(),
                    busy_scope: None,
                };
                (message, wait, retry)
            }
            error => break Err(error),
        };
        drop(probing);
        warn!(attempt = index, ?wait, "{message}; retrying");
        // An outage wait wakes when the shared one changes, and asks the
        // gate again: a sibling's answer shows the service is back. Every
        // other wait keeps its own delay.
        let shared = retry.unreachable_since.is_some();
        send_retry(sink, retry, true).await;
        sleep_retry(wait, backoff, shared).await;
    };
    if let Some(sink) = sink {
        let _ = sink
            .send(StreamEvent::Retry {
                retry: None,
                discard: result.is_err(),
            })
            .await;
    }
    result.map_err(Into::into)
}

async fn send_retry(sink: Option<&EventSink>, retry: Retry, discard: bool) {
    if let Some(sink) = sink {
        let _ = sink
            .send(StreamEvent::Retry {
                retry: Some(retry),
                discard,
            })
            .await;
    }
}

async fn sleep_retry(wait: Duration, backoff: Option<&SharedBackoff>, shared: bool) {
    match backoff {
        Some(backoff) => backoff.sleep(wait, shared).await,
        None => clock::sleep(wait).await,
    }
}

/// The wait before retrying an outage: exponential backoff with full
/// jitter, so the apps an outage cut off together come back spread over the
/// whole interval instead of at once, and at least the service's own
/// `Retry-After`, plus a spread so those asked to come back at the same
/// moment do not.
pub(crate) fn outage_wait(base_delay: Duration, attempt: u32, after: Option<Duration>) -> Duration {
    let wait = backoff_step(base_delay, attempt).mul_f64(spread());
    after.map_or(wait, |after| {
        wait.max(after + (after / 4).max(Duration::from_secs(1)).mul_f64(spread()))
    })
}

/// Exponential backoff step for 1-based `attempt`, capped at [`MAX_BACKOFF`].
pub(crate) fn backoff_step(base_delay: Duration, attempt: u32) -> Duration {
    base_delay
        .saturating_mul(1 << attempt.saturating_sub(1).min(16))
        .min(MAX_BACKOFF)
}

/// Jittered wait for a rate-limit retry: exponential backoff capped at
/// [`MAX_BACKOFF`], floored by any server `Retry-After` plus positive jitter so
/// a short `Retry-After` cannot defeat backoff while a longer one is still
/// honoured.
fn rate_limit_wait(base_delay: Duration, attempt: u32, after: Option<Duration>) -> Duration {
    let exp_wait = backoff_step(base_delay, attempt).mul_f64(jitter());
    match after {
        Some(after) => {
            let after_wait = after + (after / 4).max(Duration::from_secs(1)).mul_f64(spread());
            exp_wait.max(after_wait)
        }
        None => exp_wait,
    }
}

/// Over 0.5 up to 1.0: scales a backoff step down by a random share.
pub(crate) fn jitter() -> f64 {
    0.5 + spread() / 2.0
}

/// Over 0.0 up to 1.0, uniformly random: spreads the retries of many threads
/// that failed at the same instant, and is never zero, so a wait on top of a
/// server's `retry-after` always lands after it. Each draw hashes a fresh
/// counter with `RandomState`'s per-process random keys, so it does not
/// depend on the clock's resolution.
pub(crate) fn spread() -> f64 {
    static DRAWS: AtomicU64 = AtomicU64::new(0);
    let draw = DRAWS.fetch_add(1, Ordering::Relaxed);
    let hash = RandomState::new().hash_one((std::thread::current().id(), draw));
    ((hash >> 11) + 1) as f64 / (1u64 << 53) as f64
}

/// Whether `base_url` answers HTTP at all: any status counts, since the
/// question is reachability, not authorization, except a 502, 503 or 504,
/// which says the service behind it is unavailable.
pub async fn reachable(base_url: &str) -> bool {
    let Ok(http) = rustls_provider::http_client()
        .user_agent(crate::build::user_agent())
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
    else {
        return false;
    };
    http.get(format!("{}/models", base_url.trim_end_matches('/')))
        .send()
        .await
        .is_ok_and(|response| !matches!(response.status().as_u16(), 502..=504))
}

pub(crate) fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    value
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
        .or_else(|| {
            httpdate::parse_http_date(value).ok().map(|date| {
                date.duration_since(std::time::SystemTime::now())
                    .unwrap_or_default()
            })
        })
}

/// The longest reply a refusal says the caller's credit still covers: a
/// gateway that reserves credit for the longest reply a request allows
/// (OpenRouter, which reserves a model's whole output budget when a request
/// sets none) refuses with HTTP 402 "You requested up to N tokens, but can
/// only afford M." A request asking for at most M then runs, so the reply is
/// as long as the balance pays for; no fixed limit is chosen here. Only that
/// sentence, in a 402 as `send` reports one (`<api>: HTTP 402 …: <body>`),
/// counts; any other wording stays final.
pub(crate) fn affordable_output(error: &RequestError) -> Option<u64> {
    let RequestError::Terminal(message) = error else {
        return None;
    };
    // The status is the first one the message names, not one a body quotes.
    let (_, after) = message.split_once(": HTTP ")?;
    let (status, body) = after.split_once(": ")?;
    if !status.starts_with("402 ") && status != "402" {
        return None;
    }
    let said = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|body| body["error"]["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| body.to_owned());
    let (_, rest) = said.split_once("You requested up to ")?;
    let (requested, rest) = whole_number(rest)?;
    let rest = rest.strip_prefix(" tokens, but can only afford ")?;
    let (afford, rest) = whole_number(rest)?;
    // The number ends the sentence: "afford 13333." or "afford 13333", not
    // "afford 13.5".
    let ends = match rest.strip_prefix('.') {
        Some(after) => !after.starts_with(|character: char| character.is_ascii_digit()),
        None => rest.is_empty() || rest.starts_with(char::is_whitespace),
    };
    if !ends {
        return None;
    }
    (afford > 0 && afford < requested).then_some(afford)
}

/// A whole number of plain digits at the start of `text`, and what follows.
fn whole_number(text: &str) -> Option<(u64, &str)> {
    let end = text
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(text.len());
    Some((text[..end].parse().ok()?, &text[end..]))
}

pub(crate) struct HttpErrorBody {
    pub(crate) text: Option<String>,
    pub(crate) html_content_type: bool,
}

/// Whether `headers` declare an HTML media type (`text/html` or
/// `application/xhtml+xml`), ignoring MIME parameters such as `; charset=...`.
pub fn is_html_content_type(headers: &reqwest::header::HeaderMap) -> bool {
    headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .is_some_and(|media| {
            media.eq_ignore_ascii_case("text/html")
                || media.eq_ignore_ascii_case("application/xhtml+xml")
        })
}

/// Whether `body` structurally starts like an HTML document (`<!doctype html>`,
/// `<html>`, `<head>`, or `<body>`, after optional BOM, whitespace, and HTML
/// comments), without matching natural-language words or generic XML payloads.
fn looks_like_html_document(body: &str) -> bool {
    let mut trimmed = body.trim_start_matches('\u{feff}').trim_start();
    while let Some(rest) = trimmed.strip_prefix("<!--") {
        let Some(end) = rest.find("-->") else {
            return false;
        };
        trimmed = rest[end + 3..].trim_start();
    }
    let bytes = trimmed.as_bytes();
    if !bytes.starts_with(b"<") || !bytes.contains(&b'>') {
        return false;
    }
    if bytes
        .get(..9)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"<!doctype"))
        && bytes.get(9).is_some_and(u8::is_ascii_whitespace)
    {
        let after = bytes[10..].trim_ascii_start();
        return after
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"html"))
            && after
                .get(4)
                .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/');
    }
    [
        b"<html".as_slice(),
        b"<head".as_slice(),
        b"<body".as_slice(),
    ]
    .iter()
    .any(|tag| {
        bytes
            .get(..tag.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(tag))
            && bytes
                .get(tag.len())
                .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
    })
}

/// Whether an HTTP error response is an HTML page rather than a JSON API
/// payload. Valid JSON objects and arrays always win even when a proxy
/// mislabels `Content-Type`, and empty-body 404s stay plain so rolling-out-route
/// retries keep working.
pub fn is_html_error(status: reqwest::StatusCode, html_content_type: bool, body: &str) -> bool {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return html_content_type && status != reqwest::StatusCode::NOT_FOUND;
    }
    if matches!(
        serde_json::from_str::<Value>(trimmed),
        Ok(Value::Object(_) | Value::Array(_))
    ) {
        return false;
    }
    html_content_type || looks_like_html_document(trimmed)
}

/// The `host[:port]` authority of `url`, falling back to `url` if unparseable.
pub fn error_host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|parsed| {
            let host = parsed.host_str()?;
            Some(match parsed.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_owned(),
            })
        })
        .unwrap_or_else(|| url.to_owned())
}

/// A single-line, whitespace-collapsed, UTF-8-safe excerpt for debug logs.
pub fn capped_error_excerpt(body: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut pending_space = false;
    let mut truncated = false;
    for ch in body.chars() {
        if ch.is_whitespace() || ch.is_control() {
            if count > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if count == max_chars {
                truncated = true;
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count == max_chars {
            truncated = true;
            break;
        }
        out.push(ch);
        count += 1;
    }
    if truncated {
        while out.ends_with(' ') {
            out.pop();
        }
        out.push_str("...");
    }
    out
}

/// Plain-language error shown when an HTTP error returned an HTML page instead
/// of an API response, naming the host, HTTP status, likely reason, and next
/// step without dumping raw HTML.
pub fn html_error_message(status: reqwest::StatusCode, url: &str) -> String {
    let host = error_host(url);
    if status == reqwest::StatusCode::FORBIDDEN {
        format!(
            "The request to {host} was blocked before it reached the service (HTTP {status}). \
             A network, proxy, firewall, or regional restriction may be blocking access. \
             Check your network, VPN, or proxy, then try again."
        )
    } else {
        format!(
            "{host} returned an HTML error page instead of an API response (HTTP {status}). \
             A network, proxy, firewall, or gateway may have intercepted or failed the request. \
             Check your network, VPN, or proxy, then try again."
        )
    }
}

/// Formats an error together with its `std::error::Error::source()` chain,
/// skipping empty or duplicate trailing messages so wrappers such as
/// `reqwest`'s `error decoding response body` retain the underlying transport
/// or framing cause.
pub(crate) fn format_error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut out = String::new();
    let mut prev = String::new();
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    for _ in 0..16 {
        let Some(err) = current else {
            break;
        };
        let text = err.to_string();
        let trimmed = text.trim();
        if !trimmed.is_empty() && !prev.ends_with(trimmed) {
            if !out.is_empty() {
                out.push_str(": ");
            }
            out.push_str(trimmed);
            prev = trimmed.to_owned();
        }
        current = err.source();
    }
    if out.is_empty() {
        "unknown stream error".to_owned()
    } else {
        out
    }
}

fn header_values(headers: &reqwest::header::HeaderMap, name: &str) -> Option<String> {
    let mut joined = String::new();
    for value in headers.get_all(name) {
        let Ok(text) = value.to_str() else {
            continue;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !joined.is_empty() {
            joined.push_str(", ");
        }
        joined.push_str(trimmed);
    }
    let excerpt = capped_error_excerpt(&joined, 128);
    (!excerpt.is_empty()).then_some(excerpt)
}

/// Safe response and transfer metadata carried across one streaming attempt so
/// a mid-stream read error logs HTTP framing, encoding, request ID, progress,
/// and the full underlying error source chain without exposing message content
/// or credentials.
pub(crate) struct StreamDiagnostics {
    host: String,
    api: &'static str,
    model: String,
    status: u16,
    content_type: Option<String>,
    content_encoding: Option<String>,
    transfer_encoding: Option<String>,
    content_length: Option<u64>,
    request_id: Option<String>,
    started_at: Instant,
    bytes_read: u64,
    chunks_read: u64,
}

impl StreamDiagnostics {
    pub(crate) fn new(
        api: &'static str,
        endpoint: &Endpoint,
        body: &Value,
        response: &reqwest::Response,
    ) -> Self {
        let headers = response.headers();
        let request_id = header_values(headers, "x-request-id")
            .or_else(|| header_values(headers, "request-id"))
            .or_else(|| header_values(headers, "cf-ray"));
        Self {
            host: error_host(&endpoint.base_url),
            api,
            model: body["model"].as_str().unwrap_or_default().to_owned(),
            status: response.status().as_u16(),
            content_type: header_values(headers, "content-type"),
            content_encoding: header_values(headers, "content-encoding"),
            transfer_encoding: header_values(headers, "transfer-encoding"),
            content_length: response.content_length(),
            request_id,
            started_at: Instant::now(),
            bytes_read: 0,
            chunks_read: 0,
        }
    }

    pub(crate) fn record_chunk(&mut self, len: usize) {
        self.bytes_read = self.bytes_read.saturating_add(len as u64);
        self.chunks_read = self.chunks_read.saturating_add(1);
    }

    pub(crate) fn read_error(&self, prefix: &str, error: reqwest::Error) -> RequestError {
        let error = error.without_url();
        let detail = format_error_chain(&error);
        warn!(
            host = %self.host,
            api = self.api,
            model = %self.model,
            status = self.status,
            content_type = self.content_type.as_deref().unwrap_or("-"),
            content_encoding = self.content_encoding.as_deref().unwrap_or("-"),
            transfer_encoding = self.transfer_encoding.as_deref().unwrap_or("-"),
            content_length = self.content_length,
            request_id = self.request_id.as_deref().unwrap_or("-"),
            bytes_read = self.bytes_read,
            chunks_read = self.chunks_read,
            elapsed_ms = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
            error = %detail,
            "model response stream read failed"
        );
        RequestError::Retryable {
            message: format!("{prefix}stream read failed: {detail}"),
            after: None,
        }
    }
}

pub(crate) async fn read_http_error(
    response: reqwest::Response,
    timeout: Duration,
) -> HttpErrorBody {
    let html_content_type = is_html_content_type(response.headers());
    let text = match tokio::time::timeout(timeout, response.text()).await {
        Ok(Ok(text)) => Some(text),
        Ok(Err(_)) => Some(String::new()),
        Err(_) => None,
    };
    HttpErrorBody {
        text,
        html_content_type,
    }
}

pub(crate) fn format_http_error(
    path: &str,
    status: reqwest::StatusCode,
    base_url: &str,
    error_body: &HttpErrorBody,
    idle_timeout: Duration,
    late: &str,
) -> String {
    match error_body.text.as_deref() {
        Some(text) if is_html_error(status, error_body.html_content_type, text) => {
            let host = error_host(base_url);
            warn!(
                status = status.as_u16(),
                host = %host,
                path,
                excerpt = %capped_error_excerpt(text, 200),
                "model endpoint returned an HTML error page"
            );
            format!("{}{late}", html_error_message(status, base_url))
        }
        Some(text) => format!("{path}: HTTP {status}: {}{late}", text.trim()),
        None => format!("{path}: HTTP {status} body not received within {idle_timeout:?}{late}"),
    }
}

pub(crate) fn quota_error(text: &str) -> bool {
    let Ok(body) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    [
        body["error"]["code"].as_str(),
        body["error"]["type"].as_str(),
    ]
    .into_iter()
    .flatten()
    .any(quota_code)
}

/// Whether a service or vendor error `code` / `type` names an exhausted
/// quota or allowance, which is final until renewed or topped up.
pub fn quota_code(code: &str) -> bool {
    matches!(
        code,
        "insufficient_quota"
            | "quota_exhausted"
            | "billing_hard_limit_reached"
            | "credit_balance_too_low"
            | "usage_limit_reached"
    )
}

/// Pre-attempt guard evaluated immediately before every HTTP attempt (including
/// retries and auth refreshes). Returning an error aborts the call without
/// sending the request.
pub type Preflight = Arc<dyn Fn() -> std::result::Result<(), RequestError> + Send + Sync>;

/// Extra outbound request headers and required response headers verified
/// immediately upon receiving HTTP response headers, before reading any
/// response body or stream event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeaderPolicy {
    pub request_headers: Vec<(String, String)>,
    pub required_response_headers: Vec<(String, String)>,
    pub failure_message: String,
}

impl HeaderPolicy {
    pub fn is_empty(&self) -> bool {
        self.request_headers.is_empty() && self.required_response_headers.is_empty()
    }

    pub fn apply_to(&self, headers: &mut reqwest::header::HeaderMap) -> Result<()> {
        for (name, value) in &self.request_headers {
            let header_name = reqwest::header::HeaderName::from_bytes(name.trim().as_bytes())
                .with_context(|| format!("invalid request header name {name:?}"))?;
            let header_value = reqwest::header::HeaderValue::from_str(value.trim())
                .with_context(|| format!("invalid request header value for {name:?}"))?;
            headers.insert(header_name, header_value);
        }
        Ok(())
    }

    pub fn verify_response(
        &self,
        headers: &reqwest::header::HeaderMap,
    ) -> std::result::Result<(), RequestError> {
        for (name, expected) in &self.required_response_headers {
            let expected = expected.trim();
            let mut saw = false;
            for value in headers.get_all(name.as_str()) {
                saw = true;
                let matched = value
                    .to_str()
                    .ok()
                    .is_some_and(|raw| raw.trim().eq_ignore_ascii_case(expected));
                if !matched {
                    return Err(RequestError::Terminal(self.failure_text(name, expected)));
                }
            }
            if !saw {
                return Err(RequestError::Terminal(self.failure_text(name, expected)));
            }
        }
        Ok(())
    }

    fn failure_text(&self, name: &str, expected: &str) -> String {
        if !self.failure_message.is_empty() {
            self.failure_message.clone()
        } else {
            format!("response missing required header {name}: {expected}")
        }
    }
}

pub struct HttpClient {
    authorizer: Authorizer,
    dialect: Dialect,
    retry: RetryPolicy,
    headers: reqwest::header::HeaderMap,
    breakpoints_rejected: AtomicBool,
    backoff: Option<Arc<SharedBackoff>>,
    provider_name: Option<String>,
}

/// How many clients the wire clients share, each holding one HTTP/2
/// connection per host. A server allows a bounded number of concurrent
/// streams on a connection (commonly 100), and a request past that waits
/// for a stream to end rather than opening another connection.
pub const SHARED_CLIENTS: usize = 8;

/// Decrements its slot's in-flight count on every exit path (completion, error,
/// timeout, dropped future, or panic unwind).
struct InFlight(&'static AtomicUsize);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Holds an active request's slot on one of the shared HTTP clients until the
/// request and its response body finish, error, time out, cancel, or unwind.
#[must_use]
pub(crate) struct ClientLease {
    pub(crate) client: reqwest::Client,
    _in_flight: Option<InFlight>,
}

impl ClientLease {
    pub(crate) fn fixed(client: reqwest::Client) -> Self {
        Self {
            client,
            _in_flight: None,
        }
    }
}

static SHARED_IN_FLIGHT: [[AtomicUsize; SHARED_CLIENTS]; 2] =
    [const { [const { AtomicUsize::new(0) }; SHARED_CLIENTS] }; 2];

static SHARED_CHECKOUTS: [[AtomicUsize; SHARED_CLIENTS]; 2] =
    [const { [const { AtomicUsize::new(0) }; SHARED_CLIENTS] }; 2];

/// Current in-flight request count per shared client slot for the active HTTP mode.
pub fn shared_in_flight() -> [usize; SHARED_CLIENTS] {
    let counts = &SHARED_IN_FLIGHT[usize::from(rustls_provider::http1_only())];
    std::array::from_fn(|idx| counts[idx].load(Ordering::Acquire))
}

/// Cumulative checkout count per shared client slot for the active HTTP mode.
pub fn shared_checkouts() -> [usize; SHARED_CLIENTS] {
    let counts = &SHARED_CHECKOUTS[usize::from(rustls_provider::http1_only())];
    std::array::from_fn(|idx| counts[idx].load(Ordering::Acquire))
}

/// Checks out the least-busy shared client for one request (including response
/// body streaming). Scanning from slot 0 keeps a single-agent user on one warm
/// connection while spreading concurrent requests evenly across all 8 clients.
pub(crate) fn checkout_shared_client() -> Result<ClientLease> {
    static CLIENTS: [[OnceLock<reqwest::Client>; SHARED_CLIENTS]; 2] =
        [const { [const { OnceLock::new() }; SHARED_CLIENTS] }; 2];
    static PICK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let http1_only = rustls_provider::http1_only();
    let mode = usize::from(http1_only);
    let counts = &SHARED_IN_FLIGHT[mode];
    let guard = {
        let _pick = PICK.lock();
        let best = (0..SHARED_CLIENTS)
            .min_by_key(|&idx| counts[idx].load(Ordering::Acquire))
            .unwrap_or(0);
        counts[best].fetch_add(1, Ordering::AcqRel);
        SHARED_CHECKOUTS[mode][best].fetch_add(1, Ordering::Release);
        (best, InFlight(&counts[best]))
    };
    let slot = &CLIENTS[mode][guard.0];
    let client = match slot.get() {
        Some(client) => client.clone(),
        None => {
            let built = http_client_builder_for(http1_only).build()?;
            slot.get_or_init(|| built).clone()
        }
    };
    Ok(ClientLease {
        client,
        _in_flight: Some(guard.1),
    })
}

/// HTTP/2 pings run only while a stream is open: they find a connection a
/// NAT or load balancer dropped without a word, which would otherwise hold
/// every stream on it until each one's `idle_timeout`.
fn http_client_builder_for(http1_only: bool) -> reqwest::ClientBuilder {
    let builder = rustls_provider::http_client_for(http1_only)
        .user_agent(crate::build::user_agent())
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20));
    if http1_only {
        builder
    } else {
        builder
            .http2_keep_alive_interval(Duration::from_secs(30))
            .http2_keep_alive_timeout(Duration::from_secs(20))
            .http2_keep_alive_while_idle(false)
    }
}

impl HttpClient {
    pub fn new(endpoint: Endpoint, retry: RetryPolicy) -> Result<Self> {
        Ok(Self {
            authorizer: Authorizer::new(endpoint)?,
            dialect: Dialect::default(),
            retry,
            headers: reqwest::header::HeaderMap::new(),
            breakpoints_rejected: AtomicBool::new(false),
            backoff: None,
            provider_name: None,
        })
    }

    pub fn with_extra_headers<'a>(
        mut self,
        headers: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Self> {
        self.authorizer = self.authorizer.with_extra_headers(headers)?;
        Ok(self)
    }

    pub fn with_header(mut self, header: Option<&str>) -> Result<Self> {
        if let Some(header) = header {
            let (name, value) = request_header(header)?;
            self.headers.insert(name, value);
        }
        Ok(self)
    }

    pub fn with_header_policy(mut self, policy: HeaderPolicy) -> Result<Self> {
        policy.apply_to(&mut self.headers)?;
        self.authorizer = self.authorizer.with_header_policy(policy);
        Ok(self)
    }

    pub fn with_preflight(mut self, preflight: Option<Preflight>) -> Self {
        self.authorizer = self.authorizer.with_preflight(preflight);
        self
    }

    pub fn with_dialect(mut self, dialect: Dialect) -> Self {
        self.dialect = dialect;
        self
    }

    /// The signed-in account a `session:` credential names.
    pub fn with_session(mut self, session: Option<Arc<dyn SessionAuth>>) -> Self {
        self.authorizer = self.authorizer.with_session(session);
        self
    }

    /// Coordinates rate-limit backoff and pause suppression across parallel
    /// clients sharing the same provider account.
    pub fn with_backoff(mut self, backoff: Option<Arc<SharedBackoff>>) -> Self {
        self.backoff = backoff;
        self
    }

    /// Display name of the provider for retry status lines.
    pub fn with_provider_name(mut self, name: Option<String>) -> Self {
        self.provider_name = name;
        self
    }

    fn endpoint(&self) -> &Endpoint {
        self.authorizer.endpoint()
    }

    /// Sends `body` to `path`. A one-shot request (a next-message preview)
    /// is sent once: a rejected sign-in is not refreshed for it.
    async fn send(
        &self,
        path: &str,
        body: &Value,
        one_shot: bool,
        resends: Option<&AtomicU32>,
    ) -> Result<SentResponse, RequestError> {
        let url = self.endpoint().url(path);
        // A ChatGPT seat routes a conversation to the replica holding its
        // prompt cache by headers, not by the body's `prompt_cache_key`.
        let conversation = body["prompt_cache_key"]
            .as_str()
            .map(|key| self.authorizer.conversation_headers(key))
            .unwrap_or_default();
        let outgoing = RequestBody::new(body, 0, &self.dialect).await?;
        let build = |http: &reqwest::Client| {
            let mut request = http
                .post(&url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .headers(self.headers.clone());
            for (name, value) in &conversation {
                request = request.header(name, value);
            }
            outgoing.attach(request)
        };
        let send = outgoing.deliver(|| async {
            if one_shot {
                self.authorizer.send_once(path, &build).await
            } else {
                self.authorizer.send(path, &build, resends).await
            }
        });
        let sent = tokio::time::timeout(self.retry.first_event_timeout, send)
            .await
            .map_err(|_| RequestError::Retryable {
                message: format!(
                    "request to {path} timed out waiting {:?} for response headers; provider acceptance is unknown",
                    self.retry.first_event_timeout
                ),
                after: None,
            })??;
        let status = sent.response.status();
        if status.is_success() {
            return Ok(sent);
        }
        let response = sent.response;
        if one_shot {
            // A provider error body can include the input. Record only the status.
            tracing::info!(
                http_status = status.as_u16(),
                "next-message preview rejected"
            );
            return Err(RequestError::Terminal(format!("HTTP {status}")));
        }
        let quota = self.dialect.quota_exhausted(response.headers());
        let after = retry_after(response.headers());
        let repeatable = self.dialect.repeatable(response.headers());
        let error_body = read_http_error(response, self.retry.idle_timeout).await;
        let message = format_http_error(
            path,
            status,
            &self.endpoint().base_url,
            &error_body,
            self.retry.idle_timeout,
            "",
        );
        let text = error_body.text.unwrap_or_default();
        if let Some(error) = usage_refusal(&self.dialect, &text) {
            return Err(error);
        }
        if quota {
            return Err(RequestError::Terminal(message));
        }
        if let Some(error) = service_error(status, &text, message.clone(), after) {
            return Err(error.unavailable(status, &self.endpoint().base_url, repeatable));
        }
        let error = serde_json::from_str::<Value>(&text)
            .map(|body| body["error"].clone())
            .unwrap_or(Value::Null);
        if error["code"] == "context_length_exceeded" {
            return Err(RequestError::ContextLimit(message));
        }
        if status == reqwest::StatusCode::BAD_REQUEST
            && let Some(param) = error["param"].as_str().filter(|param| !param.is_empty())
        {
            return Err(RequestError::UnsupportedParameter {
                param: param.to_owned(),
                message,
            });
        }
        if quota
            || quota_error(&text)
            || status.as_u16() == 401
            || status.as_u16() == 403
            || status.as_u16() == 400
        {
            return Err(RequestError::Terminal(message));
        }
        Err(
            RequestError::from_status(status, &text, message, after, &self.endpoint().base_url)
                .unavailable(status, &self.endpoint().base_url, repeatable),
        )
    }

    async fn stream_once(
        &self,
        body: &Value,
        sink: &EventSink,
        mut byte_budget: Option<usize>,
        resends: Option<&AtomicU32>,
    ) -> Result<Completion, RequestError> {
        let sent = self
            .send("responses", body, byte_budget.is_some(), resends)
            .await?;
        let (response, sent_at) = (sent.response, sent.sent_at);
        let auth_resends = resends.map_or(0, |counter| counter.swap(0, Ordering::Relaxed));
        let routing = Routing::observe(self.endpoint(), body, response.headers())
            .with_attempt(sent_at, auth_resends)
            .with_reasoning_replay(
                self.reasoning_replay(body["model"].as_str().unwrap_or_default()),
            );
        let _ = sink.send(StreamEvent::Answered(routing)).await;
        let mut diagnostics = StreamDiagnostics::new("responses", self.endpoint(), body, &response);
        let mut body = response.bytes_stream();
        let mut frames = SseFrames::default();
        let mut completion = Completion::default();
        let mut burst = ReasoningBurst::default();
        let started_at = tokio::time::Instant::now();
        let mut last_event_at = started_at;
        let mut phase = StreamPhase::FirstEvent;
        let mut deadline = started_at + self.retry.stream_timeout(phase);
        loop {
            if tokio::time::Instant::now() >= deadline {
                return Err(self.retry.stream_timeout_error("", phase));
            }
            let chunk = match tokio::time::timeout_at(deadline, body.next()).await {
                Err(_) => return Err(self.retry.stream_timeout_error("", phase)),
                Ok(None) => break,
                Ok(Some(Err(error))) => return Err(diagnostics.read_error("", error)),
                Ok(Some(Ok(chunk))) => {
                    diagnostics.record_chunk(chunk.len());
                    chunk
                }
            };
            frames.push_bounded(&chunk, &mut byte_budget)?;
            while let Some(frame) = frames.next_frame()? {
                let Some(event) = parse_frame(&frame)? else {
                    if self.dialect.progress_keepalives
                        && frame.lines().any(|line| line.starts_with(':'))
                    {
                        deadline = self.retry.keepalive_deadline(deadline, last_event_at);
                    }
                    continue;
                };
                let _ = sink.send(StreamEvent::Raw(event.clone())).await;
                if let Some(refused) = streamed_usage_refusal(&self.dialect, &event) {
                    let _ = sink.send(StreamEvent::Failed(refused.to_string())).await;
                    return Err(refused);
                }
                let event_type = event["type"].as_str().unwrap_or("");
                burst.observe_progress(event_type, &event);
                match event_type {
                    "response.output_item.added" => {
                        let item = self.dialect.output_item(event["item"].clone())?;
                        burst.observe_item(&item, false)?;
                        let _ = sink.send(StreamEvent::ItemAdded(item)).await;
                    }
                    "response.output_text.delta" => {
                        let _ = sink
                            .send(StreamEvent::TextDelta {
                                item_id: event["item_id"].as_str().unwrap_or("").to_owned(),
                                delta: event["delta"].as_str().unwrap_or("").to_owned(),
                            })
                            .await;
                    }
                    "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                        let _ = sink
                            .send(StreamEvent::ReasoningDelta {
                                item_id: event["item_id"].as_str().unwrap_or("").to_owned(),
                                delta: event["delta"].as_str().unwrap_or("").to_owned(),
                            })
                            .await;
                    }
                    "response.function_call_arguments.delta" => {
                        let _ = sink
                            .send(StreamEvent::ArgumentsDelta {
                                item_id: event["item_id"].as_str().unwrap_or("").to_owned(),
                                delta: event["delta"].as_str().unwrap_or("").to_owned(),
                            })
                            .await;
                    }
                    "response.output_item.done" => {
                        let item = self.dialect.output_item(event["item"].clone())?;
                        burst.observe_item(&item, true)?;
                        completion.items.push(item.clone());
                        let _ = sink.send(StreamEvent::ItemDone(item)).await;
                    }
                    "response.completed" => {
                        completion.usage = Usage::of_response(&event["response"]);
                        completion.response_id =
                            event["response"]["id"].as_str().unwrap_or("").to_owned();
                        let _ = sink
                            .send(StreamEvent::Completed {
                                usage: completion.usage.clone(),
                                response_id: completion.response_id.clone(),
                            })
                            .await;
                        return Ok(completion);
                    }
                    "response.incomplete"
                        if event["response"]["incomplete_details"]["reason"]
                            == "max_output_tokens" =>
                    {
                        let response = &event["response"];
                        let done: HashSet<&str> = completion
                            .items
                            .iter()
                            .filter_map(|item| match item {
                                Item::Message(message) => message.id.as_deref(),
                                Item::FunctionCall(call) => call.id.as_deref(),
                                _ => None,
                            })
                            .collect();
                        let cut = response["output"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|value| {
                                matches!(value["type"].as_str(), Some("message" | "function_call"))
                                    && value["id"].as_str().is_some_and(|id| !done.contains(id))
                            })
                            .map(|value| self.dialect.output_item(value.clone()))
                            .collect::<Result<Vec<_>, _>>()?;
                        // A token-limited answer may first appear in the terminal
                        // snapshot. Run it through the same guards before continuing.
                        for item in cut {
                            if item.has_assistant_text() {
                                let _ = sink.send(StreamEvent::ItemDone(item.clone())).await;
                            }
                            completion.items.push(item);
                        }
                        completion.usage = Usage::of_response(response);
                        completion.response_id = response["id"].as_str().unwrap_or("").to_owned();
                        completion.truncated = true;
                        let _ = sink
                            .send(StreamEvent::Completed {
                                usage: completion.usage.clone(),
                                response_id: completion.response_id.clone(),
                            })
                            .await;
                        return Ok(completion);
                    }
                    "response.failed" | "response.incomplete" | "error" => {
                        let message = event["response"]["error"]["message"]
                            .as_str()
                            .or(event["error"]["message"].as_str())
                            .or(event["message"].as_str())
                            .or(event["response"]["incomplete_details"]["reason"].as_str())
                            .unwrap_or("response failed")
                            .to_owned();
                        let _ = sink.send(StreamEvent::Failed(message.clone())).await;
                        return Err(stream_failure(&event, message));
                    }
                    _ => {}
                }
                if is_responses_progress_event(event_type) {
                    phase = if burst.open.is_empty() {
                        StreamPhase::Idle
                    } else {
                        StreamPhase::Thinking
                    };
                    last_event_at = tokio::time::Instant::now();
                    deadline = last_event_at + self.retry.stream_timeout(phase);
                }
            }
        }
        let message = "stream ended before response.completed".to_owned();
        Err(RequestError::Retryable {
            message,
            after: None,
        })
    }

    /// One tool-less, non-stored text completion. No retries, cache key, session history,
    /// or event publication. Bound the wire stream even on a seat that doesn't take a token cap.
    pub async fn preview_text(
        &self,
        model: &str,
        instructions: &str,
        input: String,
        effort: Option<&str>,
    ) -> Result<Option<String>> {
        let effort = effort.filter(|_| supports_reasoning_effort(model));
        let request = Request::preview(model, instructions, input, effort);
        let mut body = request.body_for(&self.dialect);
        // Previews have no follow-up turn that could use a reasoning summary or encrypted state.
        body["include"] = json!([]);
        // Nothing of a preview is kept or tied to a conversation: no prompt
        // cache key (from which conversation headers are also derived), and
        // `store` stays false.
        if let Some(body) = body.as_object_mut() {
            body.remove("prompt_cache_key");
        }
        if let Some(effort) = effort {
            body["reasoning"] = json!({"effort":effort});
        }
        // A ChatGPT seat takes no output-token cap; the stream budget bounds it.
        let seat = matches!(&self.endpoint().credential, Credential::Session(account) if account == "chatgpt");
        if !seat {
            // The provider counts internal reasoning against this limit before writing any text.
            body["max_output_tokens"] = json!(PREVIEW_OUTPUT_TOKENS);
        }
        let (sink, events) = mpsc::channel(1);
        drop(events);
        let done = self
            .stream_once(&body, &sink, Some(PREVIEW_STREAM_BYTES), None)
            .await?;
        Ok(done.preview_text())
    }

    /// The models `GET <base>/models` lists.
    pub async fn models(&self) -> Result<Vec<ModelEntry>> {
        let url = self.endpoint().url("models");
        crate::auth::list_models(&self.authorizer, &url, None, |http| http.get(&url)).await
    }
}

/// Hidden reasoning is normal. Only a dense run of completed, empty items
/// without intervening progress signals a stall. Never cap time spent thinking.
#[derive(Default)]
struct ReasoningBurst {
    empty: VecDeque<Instant>,
    // Reuse the stream timeout's set of open items. The bit records whether
    // this item's visible summary arrived before its completion.
    open: HashMap<String, bool>,
    // A provider can send a summary delta without an item start. Don't
    // enter the thinking timeout or retain an unbounded set of orphan IDs.
    unannounced: VecDeque<String>,
    unsafe_to_replay: bool,
}

impl ReasoningBurst {
    fn observe_progress(&mut self, kind: &str, event: &Value) {
        // After the first visible token, normal answer deltas cannot change
        // either the replay decision or an already empty counter.
        if self.unsafe_to_replay && self.empty.is_empty() && kind == "response.output_text.delta" {
            return;
        }
        let hosted = is_hosted_progress(kind);
        self.unsafe_to_replay |= hosted;
        let text = match kind {
            "response.reasoning_summary_part.added"
            | "response.reasoning_summary_part.done"
            | "response.content_part.added"
            | "response.content_part.done" => &event["part"]["text"],
            "response.mcp_call_arguments.delta"
            | "response.code_interpreter_call_code.delta"
            | "response.refusal.delta"
            | "response.output_text.delta"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"
            | "response.function_call_arguments.delta" => &event["delta"],
            "response.output_text.done"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_text.done" => &event["text"],
            "response.function_call_arguments.done" | "response.mcp_call_arguments.done" => {
                &event["arguments"]
            }
            "response.code_interpreter_call_code.done" => &event["code"],
            "response.refusal.done" => &event["refusal"],
            _ if hosted => {
                self.empty.clear();
                return;
            }
            _ => return,
        };
        if text.as_str().is_some_and(|s| !s.trim().is_empty()) {
            self.empty.clear();
            self.unsafe_to_replay |= matches!(
                kind,
                "response.output_text.delta"
                    | "response.output_text.done"
                    | "response.refusal.delta"
                    | "response.refusal.done"
                    | "response.content_part.added"
                    | "response.content_part.done"
            );
            if kind.starts_with("response.reasoning_")
                && let Some(id) = event["item_id"].as_str()
            {
                if let Some(visible) = self.open.get_mut(id) {
                    *visible = true;
                } else if !self.unannounced.iter().any(|key| key == id) {
                    // Retain overlapping summaries without growing on missing ends.
                    if self.unannounced.len() == 32 {
                        self.unannounced.pop_front();
                    }
                    self.unannounced.push_back(id.to_owned());
                }
            }
        }
    }

    fn observe_item(&mut self, item: &Item, done: bool) -> Result<(), RequestError> {
        if let Item::Reasoning(r) = item {
            let visible = r.text_parts().any(|s| !s.trim().is_empty());
            let orphan = self
                .unannounced
                .iter()
                .position(|id| id == &r.id)
                .and_then(|index| self.unannounced.remove(index))
                .is_some();
            if done {
                if !self.open.remove(&r.id).unwrap_or(false) && !visible && !orphan {
                    return self.finish_empty(Instant::now());
                }
            } else {
                *self.open.entry(r.id.clone()).or_default() |= visible || orphan;
            }
            if visible {
                self.empty.clear();
            }
        } else if is_visible_added(item) || item.has_assistant_text() {
            self.empty.clear();
        }
        Ok(())
    }

    fn finish_empty(&mut self, now: Instant) -> Result<(), RequestError> {
        const WINDOW: Duration = Duration::from_secs(30);
        const LIMIT: usize = 256;
        while self
            .empty
            .front()
            .is_some_and(|start| now.duration_since(*start) > WINDOW)
        {
            self.empty.pop_front();
        }
        self.empty.push_back(now);
        if self.empty.len() >= LIMIT {
            return Err(RequestError::EmptyReasoningBurst {
                count: self.empty.len(),
                elapsed: now.duration_since(self.empty[0]),
                unsafe_to_replay: self.unsafe_to_replay,
            });
        }
        Ok(())
    }
}

fn is_responses_progress_event(event_type: &str) -> bool {
    matches!(
        event_type,
        "response.output_item.added"
            | "response.output_item.done"
            | "response.content_part.added"
            | "response.content_part.done"
            | "response.output_text.delta"
            | "response.output_text.done"
            | "response.output_text.annotation.added"
            | "response.refusal.delta"
            | "response.refusal.done"
            | "response.reasoning_summary_part.added"
            | "response.reasoning_summary_part.done"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_text.delta"
            | "response.reasoning_text.done"
            | "response.function_call_arguments.delta"
            | "response.function_call_arguments.done"
            | "response.completed"
    ) || is_hosted_progress(event_type)
}

fn is_hosted_progress(event_type: &str) -> bool {
    matches!(
        event_type,
        "response.web_search_call.in_progress"
            | "response.web_search_call.searching"
            | "response.web_search_call.completed"
            | "response.file_search_call.in_progress"
            | "response.file_search_call.searching"
            | "response.file_search_call.completed"
            | "response.code_interpreter_call.in_progress"
            | "response.code_interpreter_call.interpreting"
            | "response.code_interpreter_call.completed"
            | "response.code_interpreter_call_code.delta"
            | "response.code_interpreter_call_code.done"
            | "response.image_generation_call.in_progress"
            | "response.image_generation_call.generating"
            | "response.image_generation_call.partial_image"
            | "response.image_generation_call.completed"
            | "response.mcp_call.in_progress"
            | "response.mcp_call.completed"
            | "response.mcp_call.failed"
            | "response.mcp_call_arguments.delta"
            | "response.mcp_call_arguments.done"
            | "response.mcp_list_tools.in_progress"
            | "response.mcp_list_tools.completed"
            | "response.mcp_list_tools.failed"
    )
}

/// Classifies a `response.failed`, `response.incomplete`, or `error` stream
/// event by every code and type it carries. The endpoint accepted the request
/// before it streamed, so an error `type` that names the server's side decides
/// whatever `code` says, even a code this client does not know. A context
/// limit and an exhausted quota or billing limit still win. Some open-weights
/// servers' Responses `error` event carries only a code (`stream_error`), so
/// its server-side codes are listed too.
fn stream_failure(event: &Value, message: String) -> RequestError {
    let errors = [&event["response"]["error"], &event["error"]];
    let codes: Vec<&str> = errors
        .iter()
        .chain([&event])
        .filter_map(|error| error["code"].as_str())
        .collect();
    let types: Vec<&str> = errors
        .iter()
        .filter_map(|error| error["type"].as_str())
        .collect();
    let any = |names: &[&str]| codes.iter().chain(&types).any(|name| names.contains(name));
    if codes.contains(&SERVICE_PAUSED) {
        RequestError::Paused {
            message,
            refusal_generation: None,
        }
    } else if let Some(&code) = codes.iter().find(|code| REFUSALS.contains(code)) {
        RequestError::Refused {
            code: code.to_owned(),
            message,
            url: None,
            refusal_generation: None,
        }
    } else if codes.contains(&"context_length_exceeded") {
        RequestError::ContextLimit(message)
    } else if codes.iter().chain(&types).any(|code| quota_code(code)) {
        let error = errors
            .iter()
            .copied()
            .find(|error| {
                error["code"].as_str().is_some_and(quota_code)
                    || error["type"].as_str().is_some_and(quota_code)
            })
            .or_else(|| errors.iter().copied().find(|error| error.is_object()))
            .cloned()
            .unwrap_or_else(|| {
                json!({
                    "code": codes.first().copied().unwrap_or_default(),
                    "message": message,
                })
            });
        let body = json!({"error": error});
        RequestError::Terminal(format!("{message}\n\nstream error: {body}"))
    } else if any(&["overloaded_error", "serving_overloaded"]) {
        RequestError::RateLimited {
            message,
            after: None,
            scope: BusyScope::Service,
        }
    } else if any(&["account_rate_limit_exceeded"]) {
        RequestError::RateLimited {
            message,
            after: None,
            scope: BusyScope::Account,
        }
    } else if any(&["rate_limit_error", "rate_limit_exceeded"]) {
        RequestError::RateLimited {
            message,
            after: None,
            scope: BusyScope::Model,
        }
    } else if any(&[
        "server_error",
        "internal_error",
        "inference_error",
        "inference_timeout",
    ]) {
        RequestError::Retryable {
            message,
            after: None,
        }
    } else {
        RequestError::Terminal(message)
    }
}

/// Splits a server-sent event byte stream into complete event frames. A frame
/// ends at a blank line under any SSE line ending and is decoded only once
/// complete, so a UTF-8 character split across chunks survives.
#[derive(Default)]
pub(crate) struct SseFrames {
    buffer: Vec<u8>,
}

impl SseFrames {
    pub(crate) fn push(&mut self, chunk: &[u8]) {
        self.buffer.extend_from_slice(chunk);
    }

    pub(crate) fn push_bounded(
        &mut self,
        chunk: &[u8],
        byte_budget: &mut Option<usize>,
    ) -> Result<(), RequestError> {
        if let Some(left) = byte_budget {
            *left = left
                .checked_sub(chunk.len())
                .ok_or_else(|| RequestError::Terminal("Preview exceeds stream budget".into()))?;
        }
        self.push(chunk);
        Ok(())
    }

    pub(crate) fn next_frame(&mut self) -> Result<Option<String>, RequestError> {
        let Some((end, separator)) = (0..self.buffer.len()).find_map(|index| {
            [&b"\r\n\r\n"[..], b"\n\n", b"\r\r"]
                .into_iter()
                .find(|separator| self.buffer[index..].starts_with(separator))
                .map(|separator| (index, separator.len()))
        }) else {
            return Ok(None);
        };
        let frame: Vec<u8> = self.buffer.drain(..end + separator).take(end).collect();
        String::from_utf8(frame)
            .map(Some)
            .map_err(|error| RequestError::Terminal(format!("stream event is not UTF-8: {error}")))
    }
}

pub(crate) fn parse_frame(frame: &str) -> Result<Option<Value>, RequestError> {
    let data: String = frame
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(str::trim_start)
        .collect::<Vec<_>>()
        .join("\n");
    if data.is_empty() || data == "[DONE]" {
        return Ok(None);
    }
    let event: Value = serde_json::from_str(&data)
        .map_err(|error| RequestError::Terminal(format!("invalid stream event JSON: {error}")))?;
    if event["type"].as_str().is_none() {
        return Err(RequestError::Terminal("stream event has no type".into()));
    }
    Ok(Some(event))
}

impl ResponsesClient for HttpClient {
    fn stream<'a>(
        &'a self,
        request: &'a Request,
        sink: EventSink,
    ) -> Pin<Box<dyn Future<Output = Result<Completion>> + Send + 'a>> {
        Box::pin(async move {
            let expanded = crate::pdf::expanded(request, &self.dialect).await?;
            let request = expanded.as_ref().unwrap_or(request);
            let resends = AtomicU32::new(0);
            loop {
                let (mut body, left_out) =
                    crate::images::fit(request.body_for(&self.dialect)).await?;
                if !left_out.is_empty() {
                    let _ = sink.send(StreamEvent::ImagesLeftOut(left_out)).await;
                }
                if self.breakpoints_rejected.load(Ordering::Relaxed)
                    && let Some(input) = body["input"].as_array_mut()
                {
                    input.iter_mut().for_each(strip_breakpoint);
                }
                self.dialect.check_size(&body)?;
                let result = with_retries_with(
                    &self.retry,
                    Some(&sink),
                    self.backoff.as_deref(),
                    self.provider_name.as_deref(),
                    &request.model,
                    |_| self.stream_once(&body, &sink, None, Some(&resends)),
                )
                .await;
                let rejected = match result.as_ref().map_err(|error| error.downcast_ref()) {
                    Err(Some(RequestError::UnsupportedParameter { param, .. })) => param.clone(),
                    _ => return result,
                };
                if rejected.contains(BREAKPOINT)
                    && !self.breakpoints_rejected.swap(true, Ordering::Relaxed)
                {
                    warn!(
                        model = %request.model,
                        base_url = %self.endpoint().base_url,
                        param = %rejected,
                        "endpoint rejects prompt_cache_breakpoint; retrying without explicit cache breakpoints"
                    );
                } else {
                    return result;
                }
            }
        })
    }

    fn reasoning_replay(&self, _model: &str) -> crate::compaction::ReasoningReplay {
        crate::compaction::ReasoningReplay::Responses {
            source: self.dialect.reasoning_source(),
            reasoning_text: self.dialect.reasoning_text,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::{Duration, SystemTime},
    };

    use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::*;

    #[test]
    fn empty_reasoning_uses_an_inclusive_rolling_window() {
        let start = Instant::now();
        let mut burst = ReasoningBurst::default();
        for i in 0..500 {
            burst.finish_empty(start + Duration::from_secs(i)).unwrap();
        }
        assert_eq!(burst.empty.len(), 31);
        // The first of 256 falls outside, then the next is exactly 30s old.
        let now = start + Duration::from_secs(600);
        burst
            .finish_empty(now - Duration::from_millis(30001))
            .unwrap();
        burst.finish_empty(now - Duration::from_secs(30)).unwrap();
        for _ in 0..254 {
            burst.finish_empty(now).unwrap();
        }
        assert!(
            matches!(burst.finish_empty(now), Err(RequestError::EmptyReasoningBurst { count: 256, elapsed, .. }) if elapsed == Duration::from_secs(30))
        );
    }

    #[test]
    fn empty_hosted_deltas_do_not_mask_a_stall_or_permit_replay() {
        let mut burst = ReasoningBurst::default();
        burst.finish_empty(Instant::now()).unwrap();
        burst.observe_progress("response.mcp_call_arguments.delta", &json!({"delta":""}));
        assert_eq!(burst.empty.len(), 1);
        assert!(burst.unsafe_to_replay);
    }

    #[test]
    fn real_progress_breaks_the_streak_but_only_committed_output_blocks_replay() {
        for (kind, event, unsafe_to_replay) in [
            (
                "response.output_text.delta",
                json!({"delta":"answer"}),
                true,
            ),
            ("response.output_text.done", json!({"text":"answer"}), true),
            (
                "response.function_call_arguments.delta",
                json!({"delta":"{"}),
                false,
            ),
            ("response.web_search_call.searching", json!({}), true),
            (
                "response.reasoning_text.delta",
                json!({"delta":"summary"}),
                false,
            ),
        ] {
            let mut burst = ReasoningBurst::default();
            burst.finish_empty(Instant::now()).unwrap();
            burst.observe_progress(kind, &event);
            assert!(burst.empty.is_empty());
            assert_eq!(burst.unsafe_to_replay, unsafe_to_replay);
        }
    }

    #[test]
    fn only_a_402_naming_the_affordable_reply_counts() {
        let refused = |status: &str, body: &str| {
            affordable_output(&RequestError::Terminal(format!(
                "chat/completions: HTTP {status}: {body}"
            )))
        };
        let said = |text: &str| json!({"error": {"message": text, "code": 402}}).to_string();
        let sentence = "This request requires more credits, or fewer max_tokens. You requested up to 65536 tokens, but can only afford 13333. To increase, visit https://openrouter.ai/settings/credits";
        assert_eq!(
            refused("402 Payment Required", &said(sentence)),
            Some(13_333)
        );
        // A plain-text body says it the same way, and the sentence may end it.
        assert_eq!(
            refused(
                "402 Payment Required",
                "You requested up to 900 tokens, but can only afford 12"
            ),
            Some(12)
        );
        for (status, body) in [
            // Another unit, a grouped number, a decimal, nothing affordable.
            (
                "402 Payment Required",
                said("You requested up to 9 requests, but can only afford 3."),
            ),
            (
                "402 Payment Required",
                said("You requested up to 65536 tokens, but can only afford 13,333."),
            ),
            (
                "402 Payment Required",
                said("You requested up to 65536 tokens, but can only afford 13.5"),
            ),
            (
                "402 Payment Required",
                said("You requested up to 65536 tokens, but can only afford 0."),
            ),
            (
                "402 Payment Required",
                said("You requested up to 100 tokens, but can only afford 100."),
            ),
            ("402 Payment Required", said("can only afford 12 requests")),
            ("402 Payment Required", said("Insufficient credits.")),
            // Another status quoting one.
            (
                "403 Forbidden",
                format!("upstream said HTTP 402: {}", said(sentence)),
            ),
            ("429 Too Many Requests", said(sentence)),
        ] {
            assert_eq!(refused(status, &body), None, "{status}: {body}");
        }
        assert_eq!(
            affordable_output(&RequestError::Retryable {
                message: format!("chat/completions: HTTP 402: {}", said(sentence)),
                after: None
            }),
            None
        );
    }

    #[test]
    fn streamed_and_answered_usage_refusals_read_alike() {
        let dialect = Dialect {
            usage_refusals: vec!["Usage Credits".into()],
            ..Dialect::default()
        };
        let said = "Fable 5 requires usage credits.";
        for event in [
            json!({"type": "error", "error": {"type": "invalid_request_error", "message": said}}),
            json!({"type": "response.failed", "response": {"error": {"code": "x", "message": said}}}),
        ] {
            assert!(matches!(
                streamed_usage_refusal(&dialect, &event),
                Some(RequestError::Refused { code, message, url: None, .. }) if code == USAGE_REFUSAL && message == said
            ));
            assert!(streamed_usage_refusal(&Dialect::default(), &event).is_none());
        }
        let other = json!({"type": "error", "error": {"message": "overloaded"}});
        assert!(streamed_usage_refusal(&dialect, &other).is_none());
        let body = json!({"error": {"message": format!("  {said} ")}}).to_string();
        assert!(matches!(
            usage_refusal(&dialect, &body),
            Some(RequestError::Refused { message, .. }) if message == said
        ));
        let empty = Dialect {
            usage_refusals: vec![String::new()],
            ..Dialect::default()
        };
        assert!(usage_refusal(&empty, &body).is_none());
    }

    /// A server that reads every flag.
    fn full() -> Dialect {
        Dialect::full()
    }

    /// A server with its own encrypted reasoning, commentary phases and one
    /// app-level cache key.
    fn meta() -> Dialect {
        Dialect {
            reasoning_scope: "meta".into(),
            message_phases: true,
            cache_key: Some("river-pilot".into()),
            ..Dialect::default()
        }
    }

    /// A server that keeps no reasoning of its own: plaintext reasoning and
    /// late results as tool messages.
    fn open_weights() -> Dialect {
        Dialect {
            reasoning_scope: "weights".into(),
            reasoning_text: true,
            late_tool_outputs: LateToolOutputs::Tool,
            ..Dialect::default()
        }
    }

    #[tokio::test]
    async fn response_header_timeout_is_not_an_outage() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 4096];
            assert!(socket.read(&mut buffer).await.unwrap() > 0);
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let error = reqwest::Client::builder()
            .read_timeout(Duration::from_millis(100))
            .build()
            .unwrap()
            .post(format!("http://{address}/v1beta/interactions"))
            .body("accepted request")
            .send()
            .await
            .unwrap_err();
        assert!(error.is_timeout());
        assert!(!error.is_connect());
        let classified =
            RequestError::from_send(error, "Gemini request failed".into(), "http://gateway");
        assert!(matches!(classified, RequestError::Retryable { .. }));
        let text = classified.to_string();
        assert!(
            text.contains("timed out waiting for response headers"),
            "{text}"
        );
        assert!(text.contains("acceptance is unknown"), "{text}");
        server.abort();
    }

    #[tokio::test]
    async fn a_connection_failure_is_unreachable() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let error = reqwest::Client::new()
            .get(format!("http://{address}"))
            .send()
            .await
            .unwrap_err();
        assert!(error.is_connect());
        let classified = RequestError::from_send(error, "request failed".into(), "http://gateway");
        assert!(matches!(classified, RequestError::Unreachable { .. }));
    }

    /// Wire clients made for many threads share pooled connections: one
    /// request from each of `8 * SHARED_CLIENTS` of them, one after another,
    /// reaches the server over far fewer connections than one each.
    #[tokio::test]
    async fn wire_clients_share_pooled_connections() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                counter.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buffer = [0; 4096];
                    loop {
                        while !request.windows(4).any(|part| part == b"\r\n\r\n") {
                            match socket.read(&mut buffer).await {
                                Ok(0) | Err(_) => return,
                                Ok(count) => request.extend_from_slice(&buffer[..count]),
                            }
                        }
                        request.clear();
                        let response = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
                        if socket.write_all(response).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let instances = 8 * SHARED_CLIENTS;
        for _ in 0..instances {
            let endpoint = Endpoint {
                base_url: format!("http://{address}/v1"),
                auth: AuthScheme::Bearer,
                credential: Credential::Token("key".into()),
            };
            let client = HttpClient::new(endpoint, RetryPolicy::default()).unwrap();
            let lease = client.authorizer.checkout().unwrap();
            let response = lease
                .client
                .get(format!("http://{address}/v1/models"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.text().await.unwrap(), "ok");
        }
        let connections = accepted.load(Ordering::SeqCst);
        assert!(
            connections < instances / 2,
            "{instances} wire clients opened {connections} connections"
        );
        server.abort();
    }

    /// An endpoint that is down for `down`: until then its name does not
    /// resolve, so every request fails before it connects, as one to a host
    /// that is down does. Once up it serves one completed response per
    /// request. The server listens from the start, holding its port, which
    /// no other test can then take. (A connection taken and reset would not
    /// do: a request the endpoint may have received is an answered failure,
    /// not an outage (`RequestError::from_send`). Nor would a port bound but
    /// not listening: on macOS a connection to it waits out its timeout,
    /// unanswered, rather than being refused.)
    async fn outage_server(down: Duration) -> (Endpoint, Arc<AtomicUsize>, Arc<Outage>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let outage = Arc::new(Outage {
            up: tokio::time::Instant::now() + down,
            address,
        });
        let served = Arc::new(AtomicUsize::new(0));
        let counter = served.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 4096];
                while !request.windows(4).any(|part| part == b"\r\n\r\n") {
                    let count = socket.read(&mut buffer).await.unwrap();
                    if count == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..count]);
                }
                counter.fetch_add(1, Ordering::SeqCst);
                let body = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"usage\":{\"total_tokens\":1}}}\n\n";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (
            Endpoint {
                base_url: format!("http://outage.test:{}/v1", address.port()),
                auth: AuthScheme::Bearer,
                credential: Credential::Token("key".into()),
            },
            served,
            outage,
        )
    }

    /// How `outage_server`'s name resolves: not at all until `up`, then to
    /// the server's address.
    struct Outage {
        up: tokio::time::Instant,
        address: std::net::SocketAddr,
    }

    impl reqwest::dns::Resolve for Outage {
        fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
            let (up, address) = (self.up, self.address);
            Box::pin(async move {
                if tokio::time::Instant::now() < up {
                    Err("the endpoint is down".into())
                } else {
                    Ok(Box::new(std::iter::once(address)) as reqwest::dns::Addrs)
                }
            })
        }
    }

    impl Outage {
        /// `HttpClient::new`, sending through a client that resolves the
        /// outage server's name as the outage does.
        fn client(self: &Arc<Self>, endpoint: Endpoint, retry: RetryPolicy) -> HttpClient {
            let mut client = HttpClient::new(endpoint, retry.clone()).unwrap();
            let http = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .read_timeout(retry.idle_timeout)
                .dns_resolver(self.clone())
                .build()
                .unwrap();
            client.authorizer = client.authorizer.with_http_client(http);
            client
        }
    }

    fn request() -> Request {
        Request {
            model: "gpt-test".into(),
            instructions: String::new(),
            input: vec![Item::user_text("go")],
            tools: Vec::new(),
            effort: None,
            thread: None,
            tools_read_only: false,
            force_tools_none: false,
            web_search: None,
        }
    }

    /// Serves `body` as one streamed answer and records the request body.
    async fn serve_once(body: &'static str) -> (Endpoint, Arc<parking_lot::Mutex<Option<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(parking_lot::Mutex::new(None));
        let record = seen.clone();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 65536];
            let sent = loop {
                let count = socket.read(&mut buffer).await.unwrap();
                request.extend_from_slice(&buffer[..count]);
                let text = String::from_utf8_lossy(&request).to_string();
                let Some((head, sent)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let length: usize = head
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|value| value.trim().parse().unwrap())
                    })
                    .unwrap();
                if sent.len() >= length {
                    break sent.to_owned();
                }
            };
            record.lock().replace(serde_json::from_str(&sent).unwrap());
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let endpoint = Endpoint {
            base_url: format!("http://{address}/v1"),
            auth: AuthScheme::Bearer,
            credential: Credential::Token("key".into()),
        };
        (endpoint, seen)
    }

    fn searching() -> crate::HostedSearch {
        crate::HostedSearch::default()
    }

    #[test]
    fn gpt_6_2_and_later_get_the_system_prompt_as_the_leading_developer_message() {
        let request = |model: &str| Request {
            model: model.into(),
            instructions: "sys".into(),
            ..request()
        };
        for model in [
            "gpt-6.2-astra",
            "gpt-6.2-sol",
            "gpt-6.10-sol",
            "gpt-7-astra",
        ] {
            let body = request(model).body_for(&full());
            assert!(body.get("instructions").is_none(), "{model}: {body}");
            assert_eq!(
                body["input"],
                json!([
                    {"type":"message","role":"developer","content":[{"type":"input_text","text":"sys"}]},
                    {"type":"message","role":"user","content":[{"type":"input_text","text":"go"}]},
                ]),
                "{model}"
            );
        }
        for model in [
            "gpt-6-astra",
            "gpt-6.1-sol",
            "gpt-5.6-luna",
            "gpt-test",
            "gpt-oss-120b",
            "o4",
        ] {
            let body = request(model).body_for(&full());
            assert_eq!(body["instructions"], "sys", "{model}");
            assert_eq!(body["input"].as_array().unwrap().len(), 1, "{model}");
        }
        // Meta's models and an open-weights server's keep `instructions`.
        for (model, dialect) in [
            ("muse-wonder-1.0", meta()),
            ("open-weights-1", open_weights()),
        ] {
            let body = request(model).body_for(&dialect);
            assert_eq!(body["instructions"], "sys", "{model}");
        }
        let empty = Request {
            instructions: String::new(),
            ..request("gpt-6.2-astra")
        }
        .body_for(&full());
        assert_eq!(empty["input"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn only_openai_requests_offer_hosted_web_search_and_its_sources() {
        let request = Request {
            tools: vec![json!({"type": "function", "name": "bash"})],
            web_search: Some(searching()),
            ..request()
        };
        let openai = request.body_for(&full());
        assert_eq!(openai["tools"][0]["name"], "bash");
        assert_eq!(openai["tools"][1]["type"], "web_search");
        assert_eq!(openai["tools"][1]["search_context_size"], "medium");
        assert_eq!(
            openai["include"],
            json!([
                "reasoning.encrypted_content",
                "web_search_call.action.sources"
            ])
        );
        for provider in [meta(), open_weights()] {
            let body = request.body_for(&provider);
            assert_eq!(body["tools"].as_array().unwrap().len(), 1, "{provider:?}");
            assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        }
        let off = Request {
            web_search: None,
            ..request.clone()
        }
        .body_for(&full());
        assert_eq!(off["tools"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn hosted_search_replaces_the_serper_tool_only_where_the_provider_hosts_it() {
        let request = Request {
            tools: vec![
                json!({"type": "function", "name": "bash"}),
                json!({"type": "function", "name": "web_search"}),
            ],
            web_search: Some(searching()),
            ..request()
        };
        let names = |body: &Value| -> Vec<String> {
            body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| {
                    tool["name"]
                        .as_str()
                        .unwrap_or(tool["type"].as_str().unwrap())
                        .to_owned()
                })
                .collect()
        };
        assert_eq!(names(&request.body_for(&full())), ["bash", "web_search"]);
        assert_eq!(
            request.body_for(&full())["tools"][1]["type"],
            "web_search",
            "OpenAI gets the hosted tool, not the function"
        );
        for provider in [meta(), open_weights()] {
            let body = request.body_for(&provider);
            assert_eq!(names(&body), ["bash", "web_search"], "{provider:?}");
            assert_eq!(
                body["tools"][1]["type"], "function",
                "{provider:?} keeps Serper"
            );
        }
        let anthropic = crate::messages::body(&Request {
            model: "claude-sonnet-5-5".into(),
            ..request.clone()
        })
        .unwrap();
        let tools = anthropic["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["name"], "bash");
        assert_eq!(tools[1]["type"], crate::hosted_search::ANTHROPIC_DYNAMIC);
    }

    #[test]
    fn hosted_records_replay_only_to_their_provider_while_search_is_offered() {
        let call = json!({"type": "web_search_call", "id": "ws_1", "status": "completed",
            "action": {"type": "search", "query": "rust release"}});
        let block = json!({"type": "anthropic_block", "id": "m:0",
            "block": {"type": "server_tool_use", "id": "srvtoolu_1", "name": "web_search", "input": {}}});
        let request = Request {
            input: vec![
                Item::user_text("go"),
                Item::Other(call.clone()),
                Item::Other(block),
                Item::Other(json!({"type": "anthropic_pause"})),
            ],
            web_search: Some(searching()),
            ..request()
        };
        let types = |body: &Value| -> Vec<String> {
            body["input"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["type"].as_str().unwrap_or("").to_owned())
                .collect()
        };
        let openai = request.body_for(&full());
        assert_eq!(types(&openai), ["message", "web_search_call"]);
        assert_eq!(openai["input"][1], call);
        for provider in [meta(), open_weights()] {
            assert_eq!(
                types(&request.body_for(&provider)),
                ["message"],
                "{provider:?}"
            );
        }
        let off = Request {
            web_search: None,
            ..request
        }
        .body_for(&full());
        assert_eq!(types(&off), ["message"]);
    }

    /// Both OpenAI routes stream the same hosted-search items. The ChatGPT
    /// subscription route's `response.completed` carries an empty `output`,
    /// so the items must come from `response.output_item.done`.
    #[tokio::test]
    async fn web_search_items_and_citations_survive_both_openai_routes() {
        for (route, body) in [
            (
                "api key",
                include_str!("fixtures/web_search_openai_api.sse"),
            ),
            (
                "subscription",
                include_str!("fixtures/web_search_openai_seat.sse"),
            ),
        ] {
            let (endpoint, seen) = serve_once(body).await;
            let client = HttpClient::new(endpoint, RetryPolicy::default())
                .unwrap()
                .with_dialect(full());
            let request = Request {
                web_search: Some(searching()),
                ..request()
            };
            let (result, _) = run(&client, &request).await;
            let completion = result.unwrap();
            let sent = seen.lock().clone().unwrap();
            assert_eq!(sent["tools"][0]["type"], "web_search", "{route}");

            let calls: Vec<&Value> = completion
                .items
                .iter()
                .filter_map(|item| match item {
                    Item::Other(other) if other["type"] == "web_search_call" => Some(other),
                    _ => None,
                })
                .collect();
            assert!(!calls.is_empty(), "{route}");
            assert_eq!(
                completion.usage.web_search_requests, 1,
                "{route}: the provider's billed count, not the page opens"
            );
            assert_eq!(calls[0]["action"]["type"], "search", "{route}");
            assert!(
                !calls[0]["action"]["sources"].as_array().unwrap().is_empty(),
                "{route}"
            );
            let Some(Item::Message(message)) = completion.items.last() else {
                panic!("{route}: the answer comes last");
            };
            let crate::item::Content::OutputText { text, annotations } = &message.content[0] else {
                panic!("{route}: output text");
            };
            assert!(!text.is_empty(), "{route}");
            assert_eq!(annotations[0]["type"], "url_citation", "{route}");
            assert!(
                annotations[0]["url"]
                    .as_str()
                    .unwrap()
                    .starts_with("https://")
            );

            // The next request replays the search and the cited answer as is.
            let replay = Request {
                input: [request.input.clone(), completion.items.clone()].concat(),
                ..request.clone()
            }
            .body_for(&full());
            let replayed = replay["input"].as_array().unwrap();
            assert!(replayed.iter().any(|item| item == calls[0]), "{route}");
            assert_eq!(
                replayed.last().unwrap()["content"][0]["annotations"][0]["type"],
                "url_citation"
            );
        }
    }

    async fn run(client: &HttpClient, request: &Request) -> (Result<Completion>, Vec<Retry>) {
        let (sink, mut events) = mpsc::channel(100);
        let (result, retries) = tokio::join!(client.stream(request, sink), async {
            let mut retries = Vec::new();
            while let Some(event) = events.recv().await {
                if let StreamEvent::Retry {
                    retry: Some(retry), ..
                } = event
                {
                    retries.push(retry);
                }
            }
            retries
        });
        (result, retries)
    }

    #[tokio::test]
    async fn rejected_cache_breakpoints_are_dropped_and_the_request_retried() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let bodies = Arc::new(parking_lot::Mutex::new(Vec::<Value>::new()));
        let seen = bodies.clone();
        tokio::spawn(async move {
            for attempt in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 65536];
                let body = loop {
                    let count = socket.read(&mut buffer).await.unwrap();
                    request.extend_from_slice(&buffer[..count]);
                    let text = String::from_utf8_lossy(&request).to_string();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let length: usize = head
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|value| value.trim().parse().unwrap())
                        })
                        .unwrap();
                    if body.len() >= length {
                        break body.to_owned();
                    }
                };
                seen.lock().push(serde_json::from_str(&body).unwrap());
                let (status, body) = if attempt == 0 {
                    ("400 Bad Request", r#"{"error":{"message":"Unknown parameter","param":"input[0].content[0].prompt_cache_breakpoint"}}"#.to_owned())
                } else {
                    ("200 OK", "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"usage\":{\"total_tokens\":1}}}\n\n".to_owned())
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let client = HttpClient::new(
            Endpoint {
                base_url: format!("http://{address}/v1"),
                auth: AuthScheme::Bearer,
                credential: Credential::Token("key".into()),
            },
            RetryPolicy::default(),
        )
        .unwrap()
        .with_dialect(full());
        let request = Request {
            input: vec![
                Item::developer_breakpoint_text("Peer events"),
                Item::user_text("go"),
            ],
            ..request()
        };
        let (result, _) = run(&client, &request).await;
        result.unwrap();
        let bodies = bodies.lock();
        assert_eq!(bodies.len(), 2);
        assert_eq!(
            bodies[0]["input"][0]["content"][0]["prompt_cache_breakpoint"],
            json!({"mode": "explicit"})
        );
        assert!(
            bodies[1]["input"][0]["content"][0]
                .get("prompt_cache_breakpoint")
                .is_none()
        );
        assert_eq!(bodies[1]["input"][0]["content"][0]["text"], "Peer events");
    }

    #[tokio::test]
    async fn answered_request_reports_its_routing_from_the_gateway_response() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            while !request.windows(4).any(|part| part == b"\r\n\r\n") {
                let count = socket.read(&mut buffer).await.unwrap();
                request.extend_from_slice(&buffer[..count]);
            }
            let body = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"usage\":{\"total_tokens\":1}}}\n\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nx-request-id: req_1\r\nopenai-organization: acme\r\nx-codex-primary-used-percent: 8\r\nset-cookie: secret=1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let endpoint = Endpoint {
            base_url: format!("http://{address}/v1"),
            auth: AuthScheme::Bearer,
            credential: Credential::Token("key".into()),
        };
        let client = HttpClient::new(endpoint.clone(), RetryPolicy::default()).unwrap();
        let request = Request {
            thread: Some("t-1".into()),
            ..request()
        };
        let (sink, mut events) = mpsc::channel(100);
        let (result, mut routing) = tokio::join!(client.stream(&request, sink), async {
            let mut routing = Vec::new();
            while let Some(event) = events.recv().await {
                if let StreamEvent::Answered(answered) = event {
                    routing.push(answered);
                }
            }
            routing
        });
        result.unwrap();
        assert_eq!(routing.len(), 1);
        assert!(routing[0].sent_at.take().is_some());
        assert_eq!(routing[0].auth_resends, 0);
        assert_eq!(
            routing,
            [Routing {
                base_url: endpoint.base_url,
                model: Some("gpt-test".into()),
                effort: None,
                provider: None,
                provider_name: None,
                route: None,
                auth: "token".into(),
                prompt_cache_key: Some("t-1".into()),
                previous_response_id: None,
                headers: [
                    ("openai-organization", "acme"),
                    ("x-codex-primary-used-percent", "8"),
                    ("x-request-id", "req_1"),
                ]
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect(),
                reasoning_included: Some(false),
                sent_at: None,
                auth_resends: 0,
                reasoning_replay: Some(crate::compaction::ReasoningReplay::Responses {
                    source: ReasoningSource::scope(ReasoningSource::LEGACY_SCOPE),
                    reasoning_text: false,
                }),
            }]
        );
    }

    #[test]
    fn routing_records_whether_the_response_included_reasoning() {
        let endpoint = Endpoint {
            base_url: "http://gateway/v1".into(),
            auth: AuthScheme::Bearer,
            credential: Credential::None,
        };
        let mut headers = HeaderMap::new();
        let absent = Routing::observe(&endpoint, &json!({}), &headers);
        assert_eq!(absent.reasoning_included, Some(false));
        headers.insert("x-reasoning-included", "true".parse().unwrap());
        let present = Routing::observe(&endpoint, &json!({}), &headers);
        assert_eq!(present.reasoning_included, Some(true));
        assert!(!present.headers.contains_key("x-reasoning-included"));

        let stored = serde_json::to_value(&absent).unwrap();
        assert_eq!(stored["reasoningIncluded"], false);
        let before: Routing =
            serde_json::from_value(json!({"baseUrl": "http://gateway/v1", "auth": "tailnet"}))
                .unwrap();
        assert_eq!(before.reasoning_included, None);
        assert_eq!(before.model, None);
    }

    #[test]
    fn routing_records_the_requested_model() {
        let endpoint = Endpoint {
            base_url: "http://gateway/v1".into(),
            auth: AuthScheme::Bearer,
            credential: Credential::None,
        };
        let named = Routing::observe(
            &endpoint,
            &json!({"model": "gpt-test", "input": []}),
            &HeaderMap::new(),
        );
        assert_eq!(serde_json::to_value(&named).unwrap()["model"], "gpt-test");
        let unnamed = Routing::observe(&endpoint, &json!({}), &HeaderMap::new());
        let stored = serde_json::to_value(&unnamed).unwrap();
        assert!(stored.get("model").is_none(), "{stored}");
    }

    #[test]
    fn routing_observes_effort_across_all_wire_apis_and_skips_sent_at_in_json() {
        let endpoint = Endpoint {
            base_url: "https://api.example/v1".into(),
            auth: AuthScheme::Bearer,
            credential: Credential::None,
        };
        let cases = [
            (
                "responses",
                json!({"model": "m", "reasoning": {"effort": "xhigh"}}),
                Some("xhigh"),
            ),
            (
                "messages",
                json!({"model": "m", "output_config": {"effort": "high"}}),
                Some("high"),
            ),
            (
                "interactions",
                json!({"model": "m", "generation_config": {"thinking_level": "medium"}}),
                Some("medium"),
            ),
            (
                "chat",
                json!({"model": "m", "reasoning_effort": "low"}),
                Some("low"),
            ),
            (
                "empty effort ignored",
                json!({"model": "m", "reasoning_effort": ""}),
                None,
            ),
            ("absent", json!({"model": "m"}), None),
        ];
        for (name, body, expected) in cases {
            let observed = Routing::observe(&endpoint, &body, &HeaderMap::new())
                .with_sent_at(SystemTime::now());
            assert_eq!(observed.effort.as_deref(), expected, "{name}");
            let stored = serde_json::to_value(&observed).unwrap();
            assert!(stored.get("sentAt").is_none(), "{name}: {stored}");
            assert!(stored.get("sent_at").is_none(), "{name}: {stored}");
            if let Some(expected) = expected {
                assert_eq!(stored["effort"], expected, "{name}");
            } else {
                assert!(stored.get("effort").is_none(), "{name}: {stored}");
            }
        }
        // RouteKind serializes as lowercase and deserializes cleanly on Routing.
        for (route, label) in [
            (RouteKind::Direct, "direct"),
            (RouteKind::Gateway, "gateway"),
            (RouteKind::Local, "local"),
        ] {
            let routing = Routing {
                base_url: "https://api.example/v1".into(),
                provider: Some("acme".into()),
                provider_name: Some("Acme".into()),
                route: Some(route),
                ..Routing::default()
            };
            let encoded = serde_json::to_value(&routing).unwrap();
            assert_eq!(encoded["route"], label);
            assert_eq!(encoded["provider"], "acme");
            assert_eq!(encoded["providerName"], "Acme");
            let decoded: Routing = serde_json::from_value(encoded).unwrap();
            assert_eq!(decoded, routing);
        }
    }

    #[tokio::test]
    async fn auth_delay_and_401_refresh_stamp_winning_send_and_count_resend() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        struct RefreshingSession {
            first_done: Arc<parking_lot::Mutex<Option<SystemTime>>>,
            refresh_done: Arc<parking_lot::Mutex<Option<SystemTime>>>,
        }
        impl SessionAuth for RefreshingSession {
            fn credentials<'a>(
                &'a self,
                rejected: Option<&'a str>,
            ) -> Pin<Box<dyn Future<Output = Result<SessionCredentials>> + Send + 'a>> {
                let rejected = rejected.map(str::to_owned);
                let first_done = self.first_done.clone();
                let refresh_done = self.refresh_done.clone();
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    let now = SystemTime::now();
                    if rejected.is_none() {
                        *first_done.lock() = Some(now);
                        Ok(SessionCredentials {
                            access_token: "stale".into(),
                            headers: Vec::new(),
                        })
                    } else {
                        *refresh_done.lock() = Some(now);
                        Ok(SessionCredentials {
                            access_token: "fresh".into(),
                            headers: Vec::new(),
                        })
                    }
                })
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for attempt in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut buf).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                }
                let response = if attempt == 0 {
                    "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_owned()
                } else {
                    let body = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_ok\",\"usage\":{\"total_tokens\":2}}}\n\n";
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let first_done = Arc::new(parking_lot::Mutex::new(None));
        let refresh_done = Arc::new(parking_lot::Mutex::new(None));
        let session = Arc::new(RefreshingSession {
            first_done: first_done.clone(),
            refresh_done: refresh_done.clone(),
        });
        let endpoint = Endpoint {
            base_url: format!("http://{address}/v1"),
            auth: AuthScheme::Bearer,
            credential: Credential::Session("acct".into()),
        };
        let client = HttpClient::new(endpoint, RetryPolicy::default())
            .unwrap()
            .with_session(Some(session));

        let started_before = SystemTime::now();
        let req = request();
        let (sink, mut events) = mpsc::channel(32);
        let (result, answered) = tokio::join!(client.stream(&req, sink), async {
            let mut answered = None;
            while let Some(event) = events.recv().await {
                if let StreamEvent::Answered(routing) = event {
                    answered = Some(routing);
                }
            }
            answered
        });
        result.unwrap();
        let routing = answered.expect("answered routing");
        let sent_at = routing.sent_at.expect("winning sent_at");
        let refresh_done = refresh_done.lock().expect("refresh ran");
        let first_done = first_done.lock().expect("initial credential ran");
        assert!(first_done > started_before);
        assert!(
            sent_at >= refresh_done,
            "sent_at must follow the 401 token refresh, not the rejected first attempt"
        );
        assert_eq!(routing.auth_resends, 1);
    }

    #[test]
    fn visibility_helpers_ignore_hidden_other_records_and_accept_hosted_tools() {
        let hidden_unknown = Item::Other(json!({"type": "provider_internal_trace", "id": "x"}));
        let hidden_pause = Item::Other(json!({"type": crate::hosted_search::ANTHROPIC_PAUSE}));
        let hidden_block = Item::Other(json!({
            "type": crate::hosted_search::ANTHROPIC_BLOCK,
            "block": {"type": "unknown_block", "id": "b1"}
        }));
        let visible_openai = Item::Other(json!({
            "type": crate::hosted_search::OPENAI_CALL,
            "id": "ws_1",
            "status": "in_progress"
        }));
        let visible_anthropic = Item::Other(json!({
            "type": crate::hosted_search::ANTHROPIC_BLOCK,
            "block": {"type": "server_tool_use", "id": "srv_1", "name": "web_search", "input": {}}
        }));
        let visible_anthropic_result = Item::Other(json!({
            "type": crate::hosted_search::ANTHROPIC_BLOCK,
            "block": {"type": "web_search_tool_result", "tool_use_id": "srv_1", "content": []}
        }));
        for hidden in [&hidden_unknown, &hidden_pause, &hidden_block] {
            assert!(!is_visible_added(hidden), "{hidden:?}");
            assert!(!is_visible_done(hidden), "{hidden:?}");
        }
        for visible in [
            &visible_openai,
            &visible_anthropic,
            &visible_anthropic_result,
        ] {
            assert!(is_visible_added(visible), "{visible:?}");
            assert!(is_visible_done(visible), "{visible:?}");
        }
    }

    #[tokio::test]
    async fn unreachable_endpoint_is_retried_until_it_answers_within_the_window() {
        let (endpoint, served, outage) = outage_server(Duration::from_millis(700)).await;
        let client = outage.client(
            endpoint,
            RetryPolicy {
                base_delay: Duration::from_millis(100),
                unreachable_window: Duration::from_secs(10),
                ..RetryPolicy::default()
            },
        );
        let started = Instant::now();
        let (result, retries) = run(&client, &request()).await;
        result.unwrap();
        assert_eq!(served.load(Ordering::SeqCst), 1);
        assert!(retries.len() >= 2, "{retries:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        let since = retries[0].unreachable_since.unwrap();
        for (index, retry) in retries.iter().enumerate() {
            assert_eq!(retry.attempt as usize, index + 2);
            assert_eq!(retry.max_attempts, 0);
            assert_eq!(retry.unreachable_since, Some(since));
            assert!(retry.delay <= MAX_BACKOFF);
        }
    }

    /// A signed-in account whose sign-in server fails its first `fails`
    /// renewals with `error`.
    struct FailingSignIn {
        fails: usize,
        asked: AtomicUsize,
        error: fn() -> anyhow::Error,
    }

    impl SessionAuth for FailingSignIn {
        fn credentials<'a>(
            &'a self,
            _rejected: Option<&'a str>,
        ) -> crate::tools::BoxFuture<'a, Result<crate::SessionCredentials>> {
            let failed = self.asked.fetch_add(1, Ordering::SeqCst) < self.fails;
            Box::pin(async move {
                if failed {
                    return Err((self.error)());
                }
                Ok(crate::SessionCredentials {
                    access_token: "renewed".into(),
                    headers: Vec::new(),
                })
            })
        }
    }

    fn sign_in_out_of_reach() -> anyhow::Error {
        crate::CredentialError::Unreachable {
            message: "Could not reach Acme.".into(),
            url: "https://auth.acme.test".into(),
        }
        .into()
    }

    /// A turn whose sign-in fails `fails` times, against a model endpoint
    /// that answers all along: its result, its retries, how often the
    /// sign-in was asked, and how many requests the endpoint got.
    async fn run_signed_in(
        fails: usize,
        error: fn() -> anyhow::Error,
        window: Duration,
    ) -> (Result<Completion>, Vec<Retry>, usize, usize) {
        let (mut endpoint, served, outage) = outage_server(Duration::ZERO).await;
        // A session goes only to a loopback server or over HTTPS.
        endpoint.base_url = endpoint.base_url.replace("outage.test", "localhost");
        endpoint.credential = Credential::Session("acme".into());
        let session = Arc::new(FailingSignIn {
            fails,
            asked: AtomicUsize::new(0),
            error,
        });
        let client = outage
            .client(
                endpoint,
                RetryPolicy {
                    base_delay: Duration::from_millis(20),
                    unreachable_window: window,
                    ..RetryPolicy::default()
                },
            )
            .with_session(Some(session.clone()));
        let (result, retries) = run(&client, &request()).await;
        let asked = session.asked.load(Ordering::SeqCst);
        (result, retries, asked, served.load(Ordering::SeqCst))
    }

    #[tokio::test]
    async fn a_sign_in_server_out_of_reach_is_waited_out_like_the_endpoint() {
        // More failures than the attempts an answered failure gets.
        let (result, retries, asked, served) =
            run_signed_in(5, sign_in_out_of_reach, Duration::from_secs(30)).await;
        result.unwrap();
        assert_eq!((retries.len(), asked, served), (5, 6, 1));
        assert!(
            retries
                .iter()
                .all(|retry| retry.unreachable_since.is_some())
        );
    }

    #[tokio::test]
    async fn a_sign_in_outage_names_the_sign_in_server_after_the_window() {
        let (result, _, _, served) =
            run_signed_in(usize::MAX, sign_in_out_of_reach, Duration::from_millis(200)).await;
        let error = result.unwrap_err();
        let Some(RequestError::Exhausted {
            outage: Some(outage),
            ..
        }) = error.downcast_ref::<RequestError>()
        else {
            panic!("{error:#}");
        };
        assert_eq!(outage.base_url, "https://auth.acme.test");
        assert_eq!(served, 0);
    }

    #[tokio::test]
    async fn an_outage_names_the_server_that_is_down_as_the_window_ends() {
        let (mut endpoint, served, outage) = outage_server(Duration::from_secs(30)).await;
        endpoint.base_url = endpoint.base_url.replace("outage.test", "localhost");
        endpoint.credential = Credential::Session("acme".into());
        let model = endpoint.base_url.clone();
        let client = outage
            .client(
                endpoint,
                RetryPolicy {
                    base_delay: Duration::from_millis(20),
                    unreachable_window: Duration::from_millis(600),
                    ..RetryPolicy::default()
                },
            )
            .with_session(Some(Arc::new(FailingSignIn {
                fails: 2,
                asked: AtomicUsize::new(0),
                error: sign_in_out_of_reach,
            })));
        let started = Instant::now();
        let (result, retries) = run(&client, &request()).await;
        let error = result.unwrap_err();
        let Some(RequestError::Exhausted {
            outage: Some(outage),
            ..
        }) = error.downcast_ref::<RequestError>()
        else {
            panic!("{error:#}");
        };
        assert_eq!(outage.base_url, model);
        // One window and one start, whichever server was down.
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            retries
                .iter()
                .all(|retry| retry.unreachable_since == Some(outage.since))
        );
        assert_eq!(served.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_sign_in_server_that_answers_without_a_token_spends_the_answered_attempts() {
        let (result, retries, asked, served) = run_signed_in(
            usize::MAX,
            || {
                crate::CredentialError::Unavailable {
                    message: "Acme could not issue a token right now (HTTP 503).".into(),
                }
                .into()
            },
            Duration::from_secs(30),
        )
        .await;
        let error = result.unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<RequestError>(),
                Some(RequestError::Exhausted { outage: None, .. })
            ),
            "{error:#}"
        );
        assert_eq!((retries.len(), asked, served), (3, 4, 0));
    }

    /// The renewal after the endpoint rejects a token is waited out too.
    #[tokio::test]
    async fn an_outage_while_renewing_a_rejected_token_is_waited_out() {
        struct Rejected(AtomicUsize);
        impl SessionAuth for Rejected {
            fn credentials<'a>(
                &'a self,
                rejected: Option<&'a str>,
            ) -> crate::tools::BoxFuture<'a, Result<crate::SessionCredentials>> {
                Box::pin(async move {
                    let token = match rejected {
                        None => "stale",
                        Some(_) if self.0.fetch_add(1, Ordering::SeqCst) == 0 => {
                            return Err(sign_in_out_of_reach());
                        }
                        Some(_) => "fresh",
                    };
                    Ok(crate::SessionCredentials {
                        access_token: token.into(),
                        headers: Vec::new(),
                    })
                })
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 4096];
                while !request.windows(4).any(|part| part == b"\r\n\r\n") {
                    let count = socket.read(&mut buffer).await.unwrap();
                    if count == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..count]);
                }
                let response = if String::from_utf8_lossy(&request).contains("Bearer fresh") {
                    let body = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"usage\":{\"total_tokens\":1}}}\n\n";
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                } else {
                    "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_owned()
                };
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let client = HttpClient::new(
            Endpoint {
                base_url: format!("http://{address}/v1"),
                auth: AuthScheme::Bearer,
                credential: Credential::Session("acme".into()),
            },
            RetryPolicy {
                base_delay: Duration::from_millis(20),
                ..RetryPolicy::default()
            },
        )
        .unwrap()
        .with_session(Some(Arc::new(Rejected(AtomicUsize::new(0)))));
        let (result, retries) = run(&client, &request()).await;
        result.unwrap();
        assert_eq!(retries.len(), 1);
        assert!(retries[0].unreachable_since.is_some());
        assert!(retries[0].reason.contains("Could not reach Acme."));
    }

    #[tokio::test]
    async fn a_sign_in_that_ended_fails_at_once() {
        let (result, retries, asked, _) = run_signed_in(
            usize::MAX,
            || anyhow::anyhow!("Sign in to Acme again."),
            Duration::from_secs(30),
        )
        .await;
        assert_eq!(result.unwrap_err().to_string(), "Sign in to Acme again.");
        assert_eq!((retries.len(), asked), (0, 1));
    }

    #[tokio::test]
    async fn unreachable_endpoint_fails_with_the_outage_after_the_window() {
        let (endpoint, served, outage) = outage_server(Duration::from_secs(30)).await;
        let client = outage.client(
            endpoint.clone(),
            RetryPolicy {
                base_delay: Duration::from_millis(50),
                unreachable_window: Duration::from_millis(600),
                ..RetryPolicy::default()
            },
        );
        let (result, retries) = run(&client, &request()).await;
        let error = result.unwrap_err();
        let Some(RequestError::Exhausted {
            attempts,
            outage: Some(outage),
            ..
        }) = error.downcast_ref::<RequestError>()
        else {
            panic!("{error:#}");
        };
        assert_eq!(outage.base_url, endpoint.base_url);
        assert_eq!(outage.attempts, *attempts);
        assert_eq!(retries.len() + 1, *attempts as usize);
        assert!(*attempts >= 3, "{attempts}");
        assert!(outage.since.elapsed().unwrap() >= Duration::from_millis(600));
        let text = format!("{error:#}");
        assert!(text.contains("unreachable for 0m00s"), "{text}");
        assert!(text.contains(&format!("{attempts} attempts")), "{text}");
        assert_eq!(served.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn zero_window_retries_an_unreachable_endpoint_like_an_answered_one() {
        let (endpoint, _, outage) = outage_server(Duration::from_secs(30)).await;
        let client = outage.client(
            endpoint,
            RetryPolicy {
                attempts: 3,
                base_delay: Duration::ZERO,
                unreachable_window: Duration::ZERO,
                ..RetryPolicy::default()
            },
        );
        let (result, retries) = run(&client, &request()).await;
        let error = result.unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<RequestError>(),
                Some(RequestError::Exhausted {
                    attempts: 3,
                    outage: None,
                    ..
                })
            ),
            "{error:#}"
        );
        assert_eq!(
            retries
                .iter()
                .map(|retry| retry.max_attempts)
                .collect::<Vec<_>>(),
            [3, 3]
        );
        assert!(
            retries
                .iter()
                .all(|retry| retry.unreachable_since.is_none())
        );
    }

    #[tokio::test]
    async fn answered_failures_keep_the_attempt_budget() {
        let calls = AtomicUsize::new(0);
        let (sink, mut events) = mpsc::channel(100);
        let policy = RetryPolicy {
            attempts: 4,
            base_delay: Duration::ZERO,
            ..RetryPolicy::default()
        };
        let result: Result<()> = with_retries(&policy, Some(&sink), || {
            calls.fetch_add(1, Ordering::SeqCst);
            async {
                Err(RequestError::Retryable {
                    message: "HTTP 503".into(),
                    after: None,
                })
            }
        })
        .await;
        drop(sink);
        let error = result.unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            "HTTP 503 (after 4 attempts; send the thread a message to retry)"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        let mut attempts = Vec::new();
        while let Some(event) = events.recv().await {
            if let StreamEvent::Retry {
                retry: Some(retry), ..
            } = event
            {
                attempts.push(retry.attempt);
            }
        }
        assert_eq!(attempts, [2, 3, 4]);
    }

    #[tokio::test]
    async fn dropping_the_call_ends_an_unreachable_wait_at_once() {
        let (endpoint, _, outage) = outage_server(Duration::from_secs(30)).await;
        let client = Arc::new(outage.client(
            endpoint,
            RetryPolicy {
                base_delay: Duration::from_secs(30),
                unreachable_window: Duration::from_secs(600),
                ..RetryPolicy::default()
            },
        ));
        let (sink, mut events) = mpsc::channel(100);
        let task = tokio::spawn(async move { client.stream(&request(), sink).await });
        loop {
            match events.recv().await {
                Some(StreamEvent::Retry { retry: Some(_), .. }) => break,
                Some(_) => {}
                None => panic!("stream ended before retrying"),
            }
        }
        task.abort();
        let joined = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("aborted call ends promptly");
        assert!(joined.unwrap_err().is_cancelled());
        assert!(
            tokio::time::timeout(Duration::from_secs(1), events.recv())
                .await
                .unwrap()
                .is_none()
        );
    }

    /// Answers the first `limited` requests with an organization rate limit,
    /// HTTP 429 carrying `headers`, then serves one completed response per
    /// request.
    async fn rate_limited_server(
        limited: usize,
        headers: &'static str,
    ) -> (Endpoint, Arc<AtomicUsize>) {
        refusing_server(
            limited,
            "429 Too Many Requests",
            headers,
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"This request would exceed your organization's rate limit of 10,000,000 input tokens per minute."}}"#,
        )
        .await
    }

    /// A server that answers its first `limited` requests with `status`,
    /// the header lines `headers` and `body`, and completes every later one.
    async fn refusing_server(
        limited: usize,
        status: &'static str,
        headers: &'static str,
        body: &'static str,
    ) -> (Endpoint, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let served = Arc::new(AtomicUsize::new(0));
        let counter = served.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 4096];
                while !request.windows(4).any(|part| part == b"\r\n\r\n") {
                    let count = socket.read(&mut buffer).await.unwrap();
                    if count == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..count]);
                }
                let (status, extra, body) = if counter.fetch_add(1, Ordering::SeqCst) < limited {
                    (status, headers, body)
                } else {
                    (
                        "200 OK",
                        "",
                        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"usage\":{\"total_tokens\":1}}}\n\n",
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (
            Endpoint {
                base_url: format!("http://{address}/v1"),
                auth: AuthScheme::Bearer,
                credential: Credential::Token("key".into()),
            },
            served,
        )
    }

    #[tokio::test(start_paused = true)]
    async fn a_retryable_answer_waits_out_the_server_s_whole_delay() {
        for (after, expected) in [
            (Duration::from_secs(90), Duration::from_secs(90)),
            (MAX_RETRY_AFTER, MAX_RETRY_AFTER),
        ] {
            let (sink, mut events) = mpsc::channel(16);
            let calls = AtomicUsize::new(0);
            let started = tokio::time::Instant::now();
            let result = with_retries(&RetryPolicy::default(), Some(&sink), || {
                let first = calls.fetch_add(1, Ordering::SeqCst) == 0;
                async move {
                    if first {
                        Err(RequestError::Retryable {
                            message: "busy".into(),
                            after: Some(after),
                        })
                    } else {
                        Ok(())
                    }
                }
            })
            .await;
            result.unwrap();
            assert_eq!(started.elapsed(), expected);
            let Some(StreamEvent::Retry {
                retry: Some(retry), ..
            }) = events.recv().await
            else {
                panic!("a retry event");
            };
            assert_eq!(retry.delay, expected);
        }
        // A longer delay than a turn waits ends the request at once, without
        // asking again early.
        let calls = AtomicUsize::new(0);
        let started = tokio::time::Instant::now();
        let error = with_retries(&RetryPolicy::default(), None, || {
            calls.fetch_add(1, Ordering::SeqCst);
            async {
                Err::<(), _>(RequestError::Retryable {
                    message: "not live".into(),
                    after: Some(Duration::from_secs(3600)),
                })
            }
        })
        .await
        .unwrap_err();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert!(error.to_string().contains("not live"), "{error}");
        // Without a server delay the backoff stays short.
        let calls = AtomicUsize::new(0);
        let started = tokio::time::Instant::now();
        with_retries(&RetryPolicy::default(), None, || {
            let first = calls.fetch_add(1, Ordering::SeqCst) == 0;
            async move {
                if first {
                    Err(RequestError::Retryable {
                        message: "busy".into(),
                        after: None,
                    })
                } else {
                    Ok(())
                }
            }
        })
        .await
        .unwrap();
        assert!(started.elapsed() <= Duration::from_secs(30));
    }

    #[tokio::test]
    async fn rate_limit_waits_out_retry_after_plus_positive_jitter() {
        let (endpoint, served) = rate_limited_server(2, "retry-after: 1\r\n").await;
        let client = HttpClient::new(
            endpoint,
            RetryPolicy {
                base_delay: Duration::ZERO,
                ..RetryPolicy::default()
            },
        )
        .unwrap();
        let started = Instant::now();
        let (result, retries) = run(&client, &request()).await;
        result.unwrap();
        assert_eq!(served.load(Ordering::SeqCst), 3);
        assert_eq!(retries.len(), 2, "{retries:?}");
        for retry in &retries {
            assert!(retry.delay > Duration::from_secs(1), "{retry:?}");
            assert!(retry.delay <= Duration::from_secs(2), "{retry:?}");
            assert!(retry.rate_limited_since.is_some(), "{retry:?}");
            assert!(retry.reason.starts_with("rate limited"), "{retry:?}");
        }
        assert!(started.elapsed() > Duration::from_secs(2));
    }

    #[tokio::test]
    async fn rate_limits_without_retry_after_outlast_the_attempt_budget() {
        let (endpoint, served) = rate_limited_server(6, "").await;
        let client = HttpClient::new(
            endpoint,
            RetryPolicy {
                attempts: 4,
                base_delay: Duration::from_millis(10),
                ..RetryPolicy::default()
            },
        )
        .unwrap();
        let (result, retries) = run(&client, &request()).await;
        result.unwrap();
        assert_eq!(served.load(Ordering::SeqCst), 7);
        assert_eq!(retries.len(), 6, "{retries:?}");
        let since = retries[0].rate_limited_since.unwrap();
        for (index, retry) in retries.iter().enumerate() {
            assert_eq!(retry.attempt as usize, index + 2);
            assert_eq!(retry.max_attempts, 0);
            assert_eq!(retry.rate_limited_since, Some(since));
            assert_eq!(retry.unreachable_since, None);
            assert!(
                retry.delay <= Duration::from_millis(10 << index),
                "{retry:?}"
            );
        }
    }

    #[test]
    fn rate_limit_wait_enforces_exponential_backoff_floor() {
        let base = Duration::from_millis(500);
        // Short Retry-After: first retry stays crisp (> 1s, <= 2s), then
        // consecutive attempts ramp exponentially up to MAX_BACKOFF.
        for _ in 0..32 {
            let first = rate_limit_wait(base, 1, Some(Duration::from_secs(1)));
            assert!(
                first > Duration::from_secs(1) && first <= Duration::from_secs(2),
                "{first:?}"
            );
            let fourth = rate_limit_wait(base, 4, Some(Duration::from_secs(1)));
            assert!(
                fourth > Duration::from_secs(2) && fourth <= Duration::from_secs(4),
                "{fourth:?}"
            );
            let fifth = rate_limit_wait(base, 5, Some(Duration::from_secs(1)));
            assert!(
                fifth > Duration::from_secs(4) && fifth <= Duration::from_secs(8),
                "{fifth:?}"
            );
            let eighth = rate_limit_wait(base, 8, Some(Duration::from_secs(1)));
            assert!(
                eighth > Duration::from_secs(30) && eighth <= MAX_BACKOFF,
                "{eighth:?}"
            );
            let tenth = rate_limit_wait(base, 10, Some(Duration::from_secs(1)));
            assert!(
                tenth > Duration::from_secs(30) && tenth <= MAX_BACKOFF,
                "{tenth:?}"
            );

            // Retry-After: 0 still ramps exponentially with positive jitter.
            let zero_first = rate_limit_wait(base, 1, Some(Duration::ZERO));
            assert!(zero_first > Duration::from_millis(250), "{zero_first:?}");
            let zero_fourth = rate_limit_wait(base, 4, Some(Duration::ZERO));
            assert!(
                zero_fourth > Duration::from_secs(2) && zero_fourth <= Duration::from_secs(4),
                "{zero_fourth:?}"
            );

            // Larger Retry-After: 30 is honoured with positive jitter, and
            // Retry-After: 90 (> MAX_BACKOFF, <= MAX_RETRY_AFTER) is not
            // truncated to MAX_BACKOFF.
            let thirty = rate_limit_wait(base, 1, Some(Duration::from_secs(30)));
            assert!(
                thirty > Duration::from_secs(30) && thirty <= Duration::from_millis(37_500),
                "{thirty:?}"
            );
            let ninety = rate_limit_wait(base, 8, Some(Duration::from_secs(90)));
            assert!(
                ninety > Duration::from_secs(90) && ninety <= Duration::from_millis(112_500),
                "{ninety:?}"
            );

            // Missing Retry-After uses plain exponential backoff capped at MAX_BACKOFF.
            let none_first = rate_limit_wait(base, 1, None);
            assert!(
                none_first > Duration::from_millis(250) && none_first <= Duration::from_millis(500),
                "{none_first:?}"
            );
            let none_eighth = rate_limit_wait(base, 8, None);
            assert!(
                none_eighth > Duration::from_secs(30) && none_eighth <= MAX_BACKOFF,
                "{none_eighth:?}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn short_retry_after_backs_off_exponentially_across_rate_limit_window() {
        let policy = RetryPolicy::default();
        for with_shared in [false, true] {
            let shared = with_shared.then(SharedBackoff::new);
            let (sink, mut rx) = mpsc::channel(64);
            let calls = AtomicUsize::new(0);
            let (result, retries) = tokio::join!(
                async {
                    let sink = sink;
                    with_retries_with(&policy, Some(&sink), shared.as_ref(), None, "m", |_| {
                        calls.fetch_add(1, Ordering::SeqCst);
                        async {
                            Err::<(), _>(RequestError::RateLimited {
                                message: "HTTP 429".into(),
                                after: Some(Duration::from_secs(1)),
                                scope: BusyScope::Service,
                            })
                        }
                    })
                    .await
                },
                async move {
                    let mut collected = Vec::new();
                    while let Some(event) = rx.recv().await {
                        if let StreamEvent::Retry {
                            retry: Some(retry), ..
                        } = event
                        {
                            collected.push(retry);
                        }
                    }
                    collected
                }
            );
            let error = result.unwrap_err();
            let Some(RequestError::Exhausted {
                attempts,
                rate_limited_for: Some(waited),
                ..
            }) = error.downcast_ref::<RequestError>()
            else {
                panic!("with_shared={with_shared}: {error:#}");
            };
            assert!(
                *waited >= policy.rate_limit_window,
                "with_shared={with_shared}: {waited:?}"
            );
            assert_eq!(
                calls.load(Ordering::SeqCst),
                *attempts as usize,
                "with_shared={with_shared}"
            );
            // With exponential backoff up to MAX_BACKOFF (60s), a 600s stall
            // makes ~20 attempts instead of hammering ~250-400 times at 1-2s.
            assert!(
                *attempts <= 30,
                "with_shared={with_shared}: expected bounded attempts, got {attempts}"
            );
            assert!(
                retries[0].delay > Duration::from_secs(1)
                    && retries[0].delay <= Duration::from_secs(2),
                "with_shared={with_shared}: first retry should stay crisp: {:?}",
                retries[0]
            );
            assert!(
                retries[3].delay > Duration::from_secs(2)
                    && retries[3].delay <= Duration::from_secs(4),
                "with_shared={with_shared}: 4th retry should escalate past Retry-After: 1: {:?}",
                retries[3]
            );
            assert!(
                retries[7].delay > Duration::from_secs(30) && retries[7].delay <= MAX_BACKOFF,
                "with_shared={with_shared}: 8th retry should reach MAX_BACKOFF band: {:?}",
                retries[7]
            );
            assert!(
                retries.iter().all(|retry| retry.delay <= MAX_BACKOFF),
                "with_shared={with_shared}: {retries:?}"
            );

            // Larger Retry-After: 30 is still respected (>= 30s with positive jitter).
            let shared_large = with_shared.then(SharedBackoff::new);
            let (sink, mut rx) = mpsc::channel(16);
            let large_calls = AtomicUsize::new(0);
            let (large_res, large_retries) = tokio::join!(
                async {
                    let sink = sink;
                    with_retries_with(
                        &policy,
                        Some(&sink),
                        shared_large.as_ref(),
                        None,
                        "m",
                        |_| {
                            let first = large_calls.fetch_add(1, Ordering::SeqCst) == 0;
                            async move {
                                if first {
                                    Err(RequestError::RateLimited {
                                        message: "HTTP 429".into(),
                                        after: Some(Duration::from_secs(30)),
                                        scope: BusyScope::Account,
                                    })
                                } else {
                                    Ok(())
                                }
                            }
                        },
                    )
                    .await
                },
                async move {
                    let mut collected = Vec::new();
                    while let Some(event) = rx.recv().await {
                        if let StreamEvent::Retry {
                            retry: Some(retry), ..
                        } = event
                        {
                            collected.push(retry);
                        }
                    }
                    collected
                }
            );
            large_res.unwrap();
            assert_eq!(large_retries.len(), 1);
            assert!(
                large_retries[0].delay > Duration::from_secs(30)
                    && large_retries[0].delay <= Duration::from_millis(37_500),
                "with_shared={with_shared}: {:?}",
                large_retries[0]
            );
        }
    }

    #[tokio::test]
    async fn rate_limit_fails_loudly_after_the_window() {
        let (endpoint, served) = rate_limited_server(usize::MAX, "").await;
        let client = HttpClient::new(
            endpoint,
            RetryPolicy {
                base_delay: Duration::from_millis(50),
                rate_limit_window: Duration::from_millis(600),
                ..RetryPolicy::default()
            },
        )
        .unwrap();
        let (result, retries) = run(&client, &request()).await;
        let error = result.unwrap_err();
        let Some(RequestError::Exhausted {
            attempts,
            outage: None,
            rate_limited_for: Some(waited),
            ..
        }) = error.downcast_ref::<RequestError>()
        else {
            panic!("{error:#}");
        };
        assert!(*waited >= Duration::from_millis(600), "{waited:?}");
        assert!(*attempts > 4, "{attempts}");
        assert_eq!(retries.len() + 1, *attempts as usize);
        assert_eq!(served.load(Ordering::SeqCst), *attempts as usize);
        let text = format!("{error:#}");
        assert!(text.contains("HTTP 429"), "{text}");
        assert!(text.contains("rate limited for 0m0"), "{text}");
        assert!(text.contains(&format!("{attempts} attempts")), "{text}");
    }

    #[tokio::test]
    async fn a_busy_service_is_waited_out_then_said_in_its_own_words() {
        let said = "Capacity is busy; try again shortly.";
        let (endpoint, served) = refusing_server(
            usize::MAX,
            "429 Too Many Requests",
            "retry-after: 0\r\n",
            r#"{"error":{"code":"capacity_busy","message":"Capacity is busy; try again shortly.","retryable":true}}"#,
        )
        .await;
        let client = HttpClient::new(
            endpoint,
            RetryPolicy {
                rate_limit_window: Duration::from_millis(1500),
                ..RetryPolicy::default()
            },
        )
        .unwrap();
        let (result, retries) = run(&client, &request()).await;
        let error = result.unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<RequestError>(),
                Some(RequestError::Exhausted {
                    rate_limited_for: Some(_),
                    ..
                })
            ),
            "{error:#}"
        );
        // Waited out as any rate limit is, with Retry-After honoured.
        assert!(!retries.is_empty());
        assert!(
            retries
                .iter()
                .all(|retry| retry.rate_limited_since.is_some())
        );
        assert_eq!(served.load(Ordering::SeqCst), retries.len() + 1);
        // The failed turn says the service's own words first, and keeps the
        // detail after them.
        let text = format!("{error:#}");
        let (first, detail) = text.split_once("\n\n").unwrap();
        assert_eq!(first, said);
        assert!(detail.starts_with("responses: HTTP 429"), "{text}");
        assert!(detail.contains("rate limited for"), "{text}");

        // Spent capacity is final: said at once, never retried.
        let said = "Capacity is unavailable for now.";
        let (endpoint, served) = refusing_server(
            usize::MAX,
            "503 Service Unavailable",
            "",
            r#"{"error":{"code":"capacity_exhausted","message":"Capacity is unavailable for now.","retryable":false}}"#,
        )
        .await;
        let client = HttpClient::new(endpoint, RetryPolicy::default()).unwrap();
        let (result, retries) = run(&client, &request()).await;
        let error = result.unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<RequestError>(),
                Some(RequestError::Terminal(_))
            ),
            "{error:#}"
        );
        assert!(retries.is_empty());
        assert_eq!(served.load(Ordering::SeqCst), 1);
        let text = format!("{error:#}");
        assert_eq!(text.split_once("\n\n").unwrap().0, said, "{text}");
    }

    #[test]
    fn rate_limits_and_overload_are_classified_apart_from_server_errors() {
        let classify = |status: u16| {
            RequestError::from_status(
                reqwest::StatusCode::from_u16(status).unwrap(),
                "{}",
                String::new(),
                None,
                "http://gateway/v1",
            )
        };
        assert!(matches!(classify(429), RequestError::RateLimited { .. }));
        assert!(matches!(classify(529), RequestError::RateLimited { .. }));
        // A 503 is an outage; a 500, 502 or 504 may have reached the model.
        assert!(matches!(classify(503), RequestError::Unreachable { .. }));
        for status in [500, 502, 504] {
            assert!(matches!(classify(status), RequestError::Retryable { .. }));
        }
        assert!(matches!(classify(404), RequestError::Terminal(_)));
    }

    #[test]
    fn a_route_answered_with_an_empty_404_is_one_not_served_yet() {
        let classify = |body: &str| {
            RequestError::from_status(
                reqwest::StatusCode::NOT_FOUND,
                body,
                format!("messages: HTTP 404 Not Found: {}", body.trim()),
                None,
                "http://gateway/v1",
            )
        };
        // A server that predates the route: tried again, and said so.
        for body in ["", " \n"] {
            let RequestError::Retryable { message, .. } = classify(body) else {
                panic!("{body:?}: {:?}", classify(body));
            };
            assert_eq!(
                message,
                "messages: HTTP 404 Not Found (no body: http://gateway/v1 does not serve \
                 this route yet; try again shortly)"
            );
        }
        // A 404 that says something is the server's answer.
        assert!(matches!(
            classify(r#"{"error":{"message":"model not found"}}"#),
            RequestError::Terminal(_)
        ));
    }

    #[test]
    fn retry_jitter_is_random_and_bounded() {
        let spreads: Vec<f64> = (0..256).map(|_| spread()).collect();
        assert!(spreads.iter().all(|value| *value > 0.0 && *value <= 1.0));
        let distinct: HashSet<u64> = spreads.iter().map(|value| value.to_bits()).collect();
        assert!(distinct.len() > 200, "{} distinct of 256", distinct.len());
        assert!(spreads.iter().any(|value| *value < 0.25), "{spreads:?}");
        assert!(spreads.iter().any(|value| *value > 0.75), "{spreads:?}");
        let jitters: Vec<f64> = (0..256).map(|_| jitter()).collect();
        assert!(jitters.iter().all(|value| *value > 0.5 && *value <= 1.0));
        let distinct: HashSet<u64> = jitters.iter().map(|value| value.to_bits()).collect();
        assert!(distinct.len() > 200, "{} distinct of 256", distinct.len());
    }

    #[tokio::test]
    async fn alternating_outage_and_rate_limits_keep_each_window_start() {
        let errors = parking_lot::Mutex::new(vec![
            RequestError::RateLimited {
                message: "HTTP 429".into(),
                after: None,
                scope: BusyScope::Account,
            },
            RequestError::Unreachable {
                message: "connect refused".into(),
                base_url: "http://gateway/v1".into(),
                after: None,
                unavailable: false,
            },
            RequestError::RateLimited {
                message: "HTTP 429".into(),
                after: None,
                scope: BusyScope::Account,
            },
            RequestError::Unreachable {
                message: "connect refused".into(),
                base_url: "http://gateway/v1".into(),
                after: None,
                unavailable: false,
            },
        ]);
        let (sink, mut events) = mpsc::channel(100);
        let policy = RetryPolicy {
            base_delay: Duration::ZERO,
            ..RetryPolicy::default()
        };
        let result: Result<()> = with_retries(&policy, Some(&sink), || {
            let error = errors.lock().pop();
            async move { error.map_or(Ok(()), Err) }
        })
        .await;
        drop(sink);
        result.unwrap();
        let mut retries = Vec::new();
        while let Some(event) = events.recv().await {
            if let StreamEvent::Retry {
                retry: Some(retry), ..
            } = event
            {
                retries.push(retry);
            }
        }
        assert_eq!(retries.len(), 4, "{retries:?}");
        let unreachable = retries[0].unreachable_since.unwrap();
        let limited = retries[1].rate_limited_since.unwrap();
        assert_eq!(retries[2].unreachable_since, Some(unreachable));
        assert_eq!(retries[3].rate_limited_since, Some(limited));
        assert!(retries.iter().all(|retry| retry.max_attempts == 0));
    }

    #[tokio::test]
    async fn dropping_the_call_ends_a_rate_limit_wait_at_once() {
        let (endpoint, _) = rate_limited_server(usize::MAX, "retry-after: 30\r\n").await;
        let client = Arc::new(HttpClient::new(endpoint, RetryPolicy::default()).unwrap());
        let (sink, mut events) = mpsc::channel(100);
        let task = tokio::spawn(async move { client.stream(&request(), sink).await });
        loop {
            match events.recv().await {
                Some(StreamEvent::Retry { retry: Some(_), .. }) => break,
                Some(_) => {}
                None => panic!("stream ended before retrying"),
            }
        }
        task.abort();
        let joined = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("aborted call ends promptly");
        assert!(joined.unwrap_err().is_cancelled());
    }

    #[test]
    fn open_weights_replays_only_its_own_plaintext_reasoning() {
        let input = json!([
            {"type":"message","role":"user","content":[{"type":"input_text","text":"go"}]},
            {"type":"reasoning","id":"rs_openai","summary":[],"encrypted_content":"openai"},
            {"type":"reasoning","id":"rs_resp_1_0","summary":[],"content":[{"type":"reasoning_text","text":"check the file"}],"source":"weights"},
            {"type":"function_call","id":"fc_1","call_id":"call_1","name":"read_file","arguments":"{}"},
            {"type":"function_call_output","call_id":"call_1","output":"done"}
        ]);
        let items: Vec<Item> = serde_json::from_value(input).unwrap();
        let Item::Reasoning(plaintext) = &items[2] else {
            panic!("open-weights reasoning did not parse as reasoning");
        };
        assert_eq!(plaintext.source(), ReasoningSource::scope("weights"));
        assert_eq!(plaintext.text(), "check the file");
        let sent = input_items(&items, &open_weights(), false);
        assert_eq!(sent.len(), 4);
        assert_eq!(
            sent[1],
            json!({"type":"reasoning","id":"rs_resp_1_0","summary":[],"content":[{"type":"reasoning_text","text":"check the file"}]})
        );
        let openai = input_items(&items, &full(), false);
        assert_eq!(openai[1]["id"], "rs_openai");
        assert!(
            openai
                .iter()
                .all(|item| item.get("content").is_none() || item["type"] == "message")
        );
    }

    #[test]
    fn a_late_result_follows_its_placeholder_as_a_tool_message_on_open_weights_and_text_elsewhere()
    {
        let input = json!([
            {"type":"message","role":"user","content":[{"type":"input_text","text":"go"}]},
            {"type":"reasoning","id":"rs_resp_1_0","summary":[],"content":[{"type":"reasoning_text","text":"start the build"}],"source":"weights"},
            {"type":"function_call","call_id":"slow","name":"bash","arguments":"{}"},
            {"type":"function_call_output","call_id":"slow","output":crate::context::RUNNING_PLACEHOLDER},
            {"type":"reasoning","id":"rs_resp_2_0","summary":[],"content":[{"type":"reasoning_text","text":"wait for it"}],"source":"weights"},
            {"type":"function_call","call_id":"fast","name":"bash","arguments":"{}"},
            {"type":"function_call_output","call_id":"fast","output":"listed"},
            {"type":"function_call_output","call_id":"slow","output":"built"}
        ]);
        let items: Vec<Item> = serde_json::from_value(input).unwrap();
        let open_weights = input_items(&items, &open_weights(), false);
        assert!(
            open_weights
                .iter()
                .all(|item| item["role"] != "user" || item == &open_weights[0]),
            "An open-weights server sees no user message after the first, so the turn keeps its reasoning: {open_weights:#?}"
        );
        assert_eq!(
            open_weights.last().unwrap(),
            &json!({"type":"function_call_output","call_id":"slow","output":"built"})
        );
        assert_eq!(
            open_weights[3]["output"],
            crate::context::RUNNING_PLACEHOLDER
        );
        let openai = input_items(&items, &full(), false);
        let late = openai.last().unwrap();
        assert_eq!(late["role"], "user");
        assert!(
            late["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("built")
        );
        assert_eq!(
            openai[..openai.len() - 1],
            without_reasoning(&open_weights)[..]
        );
    }

    fn without_reasoning(items: &[Value]) -> Vec<Value> {
        items[..items.len() - 1]
            .iter()
            .filter(|item| item["type"] != "reasoning")
            .cloned()
            .collect()
    }

    #[test]
    fn meta_request_uses_native_responses_and_keeps_only_its_own_reasoning() {
        let input = json!([
            {"type":"message","role":"user","content":[{"type":"input_text","text":"go"}]},
            {"type":"reasoning","id":"rs_openai","summary":[],"encrypted_content":"openai"},
            {"type":"reasoning","id":"msg_a:0","summary":[],"encrypted_content":"anthropic"},
            {"type":"reasoning","id":"gemini/interaction:1/0","summary":[],"encrypted_content":"gemini","native_step":{"type":"thought","signature":"gemini","summary":[],"provider_metadata":{"keep":true}}},
            {"type":"reasoning","id":"rs_meta:rs_1","summary":[],"encrypted_content":"meta","source":"meta"},
            {"type":"function_call","id":"fc_1","call_id":"call_1","name":"read_file","arguments":"{}"},
            {"type":"function_call_output","call_id":"call_1","output":"done","capture":"/captures/full.txt","exit_code":1}
        ]);
        let mut request = Request {
            model: "muse-wonder-1.0".into(),
            instructions: "be brief".into(),
            input: serde_json::from_value(input).unwrap(),
            tools: vec![],
            effort: Some("max".into()),
            thread: Some("private-thread-id".into()),
            tools_read_only: false,
            force_tools_none: false,
            web_search: None,
        };
        request.input =
            serde_json::from_str(&serde_json::to_string(&request.input).unwrap()).unwrap();
        assert_eq!(
            request.body_for(&meta()),
            json!({
                "model":"muse-wonder-1.0", "instructions":"be brief",
                "input":[
                    {"type":"message","role":"user","content":[{"type":"input_text","text":"go"}]},
                    {"type":"reasoning","id":"rs_meta:rs_1","summary":[],"encrypted_content":"meta"},
                    {"type":"function_call","call_id":"call_1","name":"read_file","arguments":"{}"},
                    {"type":"function_call_output","call_id":"call_1","output":"done"}
                ],
                "tools":[], "tool_choice":"auto", "parallel_tool_calls":true,
                "stream":true, "store":false, "include":["reasoning.encrypted_content"],
                "reasoning":{"effort":"max","summary":"auto"}, "prompt_cache_key":"river-pilot"
            })
        );
        let openai = request.body();
        assert_eq!(openai["input"][1]["encrypted_content"], "openai");
        assert_eq!(openai["input"].as_array().unwrap().len(), 4);
        assert_eq!(openai["prompt_cache_key"], "private-thread-id");
        let anthropic = crate::messages::messages(&request.input);
        let thinking: Vec<_> = anthropic
            .iter()
            .flat_map(|message| message["content"].as_array().unwrap())
            .filter(|block| block["type"] == "thinking")
            .collect();
        assert_eq!(thinking.len(), 1);
        assert_eq!(thinking[0]["signature"], "anthropic");
        let gemini = crate::interactions::input(&request.input).unwrap();
        let thoughts: Vec<_> = gemini
            .iter()
            .filter(|step| step["type"] == "thought")
            .collect();
        assert_eq!(
            thoughts,
            vec![
                &json!({"type":"thought","signature":"gemini","summary":[],"provider_metadata":{"keep":true}}),
                // No other provider's reasoning: only the documented dummy
                // ahead of the foreign call.
                &json!({"type":"thought","signature":crate::interactions::DUMMY_THOUGHT_SIGNATURE}),
            ]
        );
    }

    #[test]
    fn inline_developer_as_user_maps_only_input_developer_messages_for_enabled_dialects() {
        let request = Request {
            model: "open-weights-model".into(),
            instructions: "system prompt".into(),
            input: vec![
                Item::user_text("hi"),
                crate::context::Durable::Workspace.item("/workspace/repo"),
            ],
            tools: vec![],
            effort: None,
            thread: Some("t-1".into()),
            tools_read_only: false,
            force_tools_none: false,
            web_search: None,
        };
        let default_body = request.body_for(&Dialect::default());
        assert_eq!(default_body["instructions"], "system prompt");
        assert_eq!(default_body["input"][0]["role"], "user");
        assert_eq!(default_body["input"][1]["role"], "developer");

        let mapped_dialect = Dialect {
            inline_developer_as_user: true,
            ..Dialect::default()
        };
        let mapped_body = request.body_for(&mapped_dialect);
        assert_eq!(mapped_body["instructions"], "system prompt");
        assert_eq!(mapped_body["input"][0]["role"], "user");
        assert_eq!(mapped_body["input"][1]["role"], "user");

        // GPT-6.2+ leading system instructions (inserted after input_items) keep role=developer.
        let mut gpt_request = request;
        gpt_request.model = "gpt-6.2-astra".into();
        let gpt_body = gpt_request.body_for(&mapped_dialect);
        assert_eq!(gpt_body["input"][0]["role"], "developer");
        assert_eq!(gpt_body["input"][1]["role"], "user");
        assert_eq!(gpt_body["input"][2]["role"], "user");
    }

    #[test]
    fn meta_normalizes_imported_tool_preambles_and_reasoning_only_turns() {
        let items: Vec<Item> = serde_json::from_value(json!([
            {"type":"message","role":"user","content":[{"type":"input_text","text":"go"}]},
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":"Checking."}]},
            {"type":"reasoning","id":"msg_a:0","summary":[],"encrypted_content":"anthropic"},
            {"type":"function_call","call_id":"call_1","name":"read_file","arguments":"{}"},
            {"type":"function_call_output","call_id":"call_1","output":"done"},
            {"type":"reasoning","id":"rs_meta:rs_1","summary":[],"encrypted_content":"meta","source":"meta"},
            {"type":"message","role":"user","content":[{"type":"input_text","text":"continue"}]}
        ])).unwrap();
        let meta = input_items(&items, &meta(), false);
        assert_eq!(meta[1]["phase"], "commentary");
        assert_eq!(meta[2]["type"], "function_call");
        assert_eq!(meta[3]["call_id"], "call_1");
        assert_eq!(meta[4]["encrypted_content"], "meta");
        assert_eq!(meta[5]["role"], "assistant");
        assert_eq!(meta[6]["role"], "user");
        let openai = input_items(&items, &full(), false);
        assert!(openai[1].get("phase").is_none());
        assert_eq!(openai.len(), 5);
    }

    #[test]
    fn explicit_reasoning_sources_override_id_shapes_and_survive_history() {
        for (source, id) in [
            (ReasoningSource::scope("openai"), "contains:colon"),
            (ReasoningSource::Anthropic, "no_colon"),
            (ReasoningSource::scope("meta"), "rs_meta:rs_item"),
            (ReasoningSource::scope("meta"), "gemini/interaction/0"),
            (ReasoningSource::Gemini, "no_prefix"),
        ] {
            let item: Item = serde_json::from_value(json!({
                "type":"reasoning", "id":id, "summary":[],
                "encrypted_content":"opaque", "source":source
            }))
            .unwrap();
            let restored: Item =
                serde_json::from_str(&serde_json::to_string(&item).unwrap()).unwrap();
            let Item::Reasoning(reasoning) = restored else {
                panic!("typed reasoning");
            };
            assert_eq!(reasoning.source(), source);
            let items = [Item::Reasoning(reasoning)];
            for provider in [full(), meta()] {
                let sent = input_items(&items, &provider, false);
                assert_eq!(
                    sent.len(),
                    usize::from(source == provider.reasoning_source())
                );
                assert!(sent.iter().all(
                    |value| value.get("source").is_none() && value.get("native_step").is_none()
                ));
            }
            let anthropic = crate::messages::messages(&items);
            let thoughts = anthropic
                .iter()
                .flat_map(|message| message["content"].as_array().unwrap())
                .filter(|block| block["type"] == "thinking")
                .count();
            assert_eq!(thoughts, usize::from(source == ReasoningSource::Anthropic));
            let gemini = crate::interactions::input(&items).unwrap();
            assert_eq!(gemini.len(), usize::from(source == ReasoningSource::Gemini));
        }
    }

    #[test]
    fn retry_after_accepts_seconds_and_http_dates() {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("12"));
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(12)));
        let deadline = SystemTime::now() + Duration::from_secs(60);
        headers.insert(
            RETRY_AFTER,
            httpdate::fmt_http_date(deadline).parse().unwrap(),
        );
        let wait = retry_after(&headers).unwrap();
        assert!(wait > Duration::from_secs(58) && wait <= Duration::from_secs(60));
        headers.insert(
            RETRY_AFTER,
            HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
        );
        assert_eq!(retry_after(&headers), Some(Duration::ZERO));
        headers.insert(RETRY_AFTER, HeaderValue::from_static("not-a-delay"));
        assert_eq!(retry_after(&headers), None);
    }

    #[tokio::test]
    async fn header_policy_fails_closed_without_retry_before_consuming_stream() {
        async fn serve_once(
            response_headers: &'static str,
            body: &'static str,
        ) -> (Endpoint, Arc<AtomicUsize>, Arc<parking_lot::Mutex<String>>) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let calls = Arc::new(AtomicUsize::new(0));
            let captured = Arc::new(parking_lot::Mutex::new(String::new()));
            let calls_clone = calls.clone();
            let captured_clone = captured.clone();
            tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    calls_clone.fetch_add(1, Ordering::SeqCst);
                    let mut buf = vec![0u8; 8192];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    *captured_clone.lock() = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n{response_headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(reply.as_bytes()).await;
                    let _ = stream.shutdown().await;
                }
            });
            (
                Endpoint {
                    base_url: format!("http://{addr}/v1"),
                    auth: crate::AuthScheme::Bearer,
                    credential: crate::Credential::None,
                },
                calls,
                captured,
            )
        }

        let policy = HeaderPolicy {
            request_headers: vec![("x-test-no-trace".into(), "1".into())],
            required_response_headers: vec![("x-test-trace".into(), "off".into())],
            failure_message: "missing confirmation header".into(),
        };
        let responses_sse = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"id\":\"m1\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}]}}\n\n";
        let messages_sse = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\nevent: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let interactions_sse = "data: {\"event_type\":\"interaction.created\",\"interaction\":{\"id\":\"i1\",\"status\":\"in_progress\"}}\n\ndata: {\"event_type\":\"step.start\",\"index\":0,\"step\":{\"type\":\"model_output\"}}\n\ndata: {\"event_type\":\"step.delta\",\"index\":0,\"delta\":{\"type\":\"text\",\"text\":\"ok\"}}\n\ndata: {\"event_type\":\"step.stop\",\"index\":0}\n\ndata: {\"event_type\":\"interaction.completed\",\"interaction\":{\"id\":\"i1\",\"status\":\"completed\",\"usage\":{}}}\n\n";
        let chat_sse = "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

        let retry = RetryPolicy {
            attempts: 4,
            base_delay: Duration::ZERO,
            ..RetryPolicy::default()
        };

        // Missing header fails closed on attempt 1 with zero stream events across all 4 clients.
        for (kind, sse) in [
            ("responses", responses_sse),
            ("messages", messages_sse),
            ("interactions", interactions_sse),
            ("chat", chat_sse),
        ] {
            let (endpoint, calls, captured) = serve_once("", sse).await;
            let client: Arc<dyn ResponsesClient> = match kind {
                "responses" => Arc::new(
                    HttpClient::new(endpoint, retry.clone())
                        .unwrap()
                        .with_header_policy(policy.clone())
                        .unwrap(),
                ),
                "messages" => Arc::new(
                    crate::MessagesClient::new(endpoint, retry.clone())
                        .unwrap()
                        .with_header_policy(policy.clone())
                        .unwrap(),
                ),
                "interactions" => Arc::new(
                    crate::InteractionsClient::new(endpoint, retry.clone())
                        .unwrap()
                        .with_header_policy(policy.clone())
                        .unwrap(),
                ),
                _ => Arc::new(
                    crate::ChatClient::new(endpoint, retry.clone())
                        .unwrap()
                        .with_header_policy(policy.clone())
                        .unwrap(),
                ),
            };
            let (sink, mut events) = mpsc::channel(16);
            let error = client.stream(&request(), sink).await.unwrap_err();
            assert_eq!(
                calls.load(Ordering::SeqCst),
                1,
                "{kind} must not retry after missing required response header"
            );
            assert!(
                captured
                    .lock()
                    .to_ascii_lowercase()
                    .contains("x-test-no-trace: 1"),
                "{kind} must attach request header: {}",
                captured.lock()
            );
            assert!(
                matches!(
                    error.downcast_ref::<RequestError>(),
                    Some(RequestError::Terminal(msg)) if msg == "missing confirmation header"
                ),
                "{kind} expected terminal policy error, got: {error:#}"
            );
            while let Ok(event) = events.try_recv() {
                assert!(
                    matches!(
                        event,
                        StreamEvent::Retry {
                            retry: None,
                            discard: true
                        }
                    ),
                    "{kind} must not emit stream or retry events before failing closed: {event:?}"
                );
            }
        }

        // Echoed header (case-insensitive, trimmed) succeeds across all 4 clients.
        for (kind, sse) in [
            ("responses", responses_sse),
            ("messages", messages_sse),
            ("interactions", interactions_sse),
            ("chat", chat_sse),
        ] {
            let (endpoint, calls, _) = serve_once("X-Test-Trace:  OFF \r\n", sse).await;
            let client: Arc<dyn ResponsesClient> = match kind {
                "responses" => Arc::new(
                    HttpClient::new(endpoint, retry.clone())
                        .unwrap()
                        .with_header_policy(policy.clone())
                        .unwrap(),
                ),
                "messages" => Arc::new(
                    crate::MessagesClient::new(endpoint, retry.clone())
                        .unwrap()
                        .with_header_policy(policy.clone())
                        .unwrap(),
                ),
                "interactions" => Arc::new(
                    crate::InteractionsClient::new(endpoint, retry.clone())
                        .unwrap()
                        .with_header_policy(policy.clone())
                        .unwrap(),
                ),
                _ => Arc::new(
                    crate::ChatClient::new(endpoint, retry.clone())
                        .unwrap()
                        .with_header_policy(policy.clone())
                        .unwrap(),
                ),
            };
            let (sink, mut events) = mpsc::channel(16);
            let req = request();
            let (result, ()) = tokio::join!(client.stream(&req, sink), async {
                while events.recv().await.is_some() {}
            });
            result.unwrap_or_else(|err| panic!("{kind} should succeed when echoed: {err:#}"));
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        }

        // Session-auth 401 missing the required echo header must fail closed BEFORE
        // refreshing credentials or sending a second attempt.
        struct MockSession {
            refreshes: Arc<AtomicUsize>,
        }
        impl SessionAuth for MockSession {
            fn credentials<'a>(
                &'a self,
                rejected: Option<&'a str>,
            ) -> crate::tools::BoxFuture<'a, Result<crate::SessionCredentials>> {
                if rejected.is_some() {
                    self.refreshes.fetch_add(1, Ordering::SeqCst);
                }
                Box::pin(async {
                    Ok(crate::SessionCredentials {
                        access_token: "tok-1".into(),
                        headers: Vec::new(),
                    })
                })
            }

            fn rejected(
                &self,
                status: reqwest::StatusCode,
                _headers: &reqwest::header::HeaderMap,
            ) -> bool {
                status == reqwest::StatusCode::UNAUTHORIZED
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let auth_calls = Arc::new(AtomicUsize::new(0));
        let auth_calls_clone = auth_calls.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                auth_calls_clone.fetch_add(1, Ordering::SeqCst);
                let mut buf = vec![0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let reply =
                    "HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                let _ = stream.write_all(reply.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        let refreshes = Arc::new(AtomicUsize::new(0));
        let session: Arc<dyn SessionAuth> = Arc::new(MockSession {
            refreshes: refreshes.clone(),
        });
        let client = HttpClient::new(
            Endpoint {
                base_url: format!("http://{addr}/v1"),
                auth: crate::AuthScheme::Bearer,
                credential: crate::Credential::Session("test".into()),
            },
            retry,
        )
        .unwrap()
        .with_session(Some(session))
        .with_header_policy(policy)
        .unwrap();
        let (sink, _events) = mpsc::channel(16);
        let err = client.stream(&request(), sink).await.unwrap_err();
        assert_eq!(
            auth_calls.load(Ordering::SeqCst),
            1,
            "missing echo on 401 must fail closed before session refresh retry"
        );
        assert_eq!(
            refreshes.load(Ordering::SeqCst),
            0,
            "session refresh must not run when echo header is missing"
        );
        assert!(matches!(
            err.downcast_ref::<RequestError>(),
            Some(RequestError::Terminal(msg)) if msg == "missing confirmation header"
        ));
    }

    #[test]
    fn html_error_detection_uses_structure_and_caps_log_excerpts() {
        use reqwest::StatusCode;
        use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};

        let mut html_headers = HeaderMap::new();
        html_headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("TEXT/HTML; charset=utf-8"),
        );
        assert!(is_html_content_type(&html_headers));

        let mut xhtml_headers = HeaderMap::new();
        xhtml_headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/xhtml+xml"),
        );
        assert!(is_html_content_type(&xhtml_headers));

        let mut json_headers = HeaderMap::new();
        json_headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        assert!(!is_html_content_type(&json_headers));

        let gfe_403 = r#"<!doctype html><meta charset="utf-8"><meta name=viewport content="width=device-width, initial-scale=1"><title>403</title>403 Forbidden"#;
        assert!(is_html_error(StatusCode::FORBIDDEN, true, gfe_403));
        assert!(is_html_error(StatusCode::FORBIDDEN, false, gfe_403));
        assert!(is_html_error(
            StatusCode::FORBIDDEN,
            false,
            "\u{feff}<!-- edge -->\n<HTML lang=\"en\"><body>403</body></HTML>"
        ));
        assert!(is_html_error(StatusCode::FORBIDDEN, true, ""));
        // Bare JSON scalar primitives with text/html are still treated as HTML.
        assert!(is_html_error(StatusCode::FORBIDDEN, true, "403"));
        // Multi-byte UTF-8 bodies near byte boundaries must never panic.
        assert!(is_html_error(
            StatusCode::FORBIDDEN,
            false,
            "<html>\n拒绝</html>"
        ));
        assert!(!is_html_error(StatusCode::FORBIDDEN, false, "<错误>"));
        assert!(!is_html_error(
            StatusCode::FORBIDDEN,
            false,
            "<错误信息></错误信息>"
        ));
        assert!(!is_html_error(
            StatusCode::FORBIDDEN,
            false,
            "<!doctype a🎉>"
        ));
        // Empty 404 keeps rolling-out-route detection even with text/html.
        assert!(!is_html_error(StatusCode::NOT_FOUND, true, "  "));
        // Valid JSON never becomes HTML even if Content-Type is mislabeled.
        assert!(!is_html_error(
            StatusCode::FORBIDDEN,
            true,
            r#"{"error":{"code":"blocked","retryable":false}}"#
        ));
        // Generic XML / plain text without HTML Content-Type stays untouched.
        assert!(!is_html_error(
            StatusCode::FORBIDDEN,
            false,
            "<!DOCTYPE xml><Error><Code>AccessDenied</Code></Error>"
        ));
        assert!(!is_html_error(
            StatusCode::FORBIDDEN,
            false,
            "<Error><Message>AccessDenied</Message></Error>"
        ));
        assert!(!is_html_error(StatusCode::FORBIDDEN, false, "Forbidden"));

        assert_eq!(error_host("https://api.example.com/v1"), "api.example.com");
        assert_eq!(error_host("http://127.0.0.1:8080/v1"), "127.0.0.1:8080");

        assert_eq!(
            capped_error_excerpt("  hello\r\n\tworld  ", 20),
            "hello world"
        );
        assert_eq!(capped_error_excerpt("hello\n", 5), "hello");
        assert_eq!(capped_error_excerpt("hello ", 5), "hello");
        assert_eq!(capped_error_excerpt("hello world", 5), "hello...");
        assert_eq!(capped_error_excerpt("a  b", 2), "a...");
        assert_eq!(capped_error_excerpt("абвгдеёж", 4), "абвг...");
    }

    #[test]
    fn format_error_chain_preserves_nested_sources_and_skips_duplicate_tails() {
        #[derive(Debug)]
        struct Nested {
            message: &'static str,
            source: Option<Box<dyn std::error::Error + 'static>>,
        }
        impl std::fmt::Display for Nested {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.message)
            }
        }
        impl std::error::Error for Nested {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                self.source.as_deref()
            }
        }

        let single = Nested {
            message: "connection reset",
            source: None,
        };
        assert_eq!(format_error_chain(&single), "connection reset");

        let chain = Nested {
            message: "error decoding response body",
            source: Some(Box::new(Nested {
                message: "unexpected EOF during chunk size line",
                source: Some(Box::new(Nested {
                    message: "unexpected end of file",
                    source: None,
                })),
            })),
        };
        assert_eq!(
            format_error_chain(&chain),
            "error decoding response body: unexpected EOF during chunk size line: unexpected end of file"
        );

        let dedup_and_empty = Nested {
            message: "error decoding response body",
            source: Some(Box::new(Nested {
                message: "  ",
                source: Some(Box::new(Nested {
                    message: "body error: unexpected eof",
                    source: Some(Box::new(Nested {
                        message: "unexpected eof",
                        source: None,
                    })),
                })),
            })),
        };
        assert_eq!(
            format_error_chain(&dedup_and_empty),
            "error decoding response body: body error: unexpected eof"
        );

        let blank = Nested {
            message: "   ",
            source: None,
        };
        assert_eq!(format_error_chain(&blank), "unknown stream error");
    }

    #[test]
    fn header_values_joins_multiple_values_and_sanitizes_control_chars() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.append(
            reqwest::header::TRANSFER_ENCODING,
            reqwest::header::HeaderValue::from_static("   "),
        );
        headers.append(
            reqwest::header::TRANSFER_ENCODING,
            reqwest::header::HeaderValue::from_static("gzip"),
        );
        headers.append(
            reqwest::header::TRANSFER_ENCODING,
            reqwest::header::HeaderValue::from_bytes(b"ok\xff").unwrap(),
        );
        headers.append(
            reqwest::header::TRANSFER_ENCODING,
            reqwest::header::HeaderValue::from_bytes(b"chunked\tfoo").unwrap(),
        );
        assert_eq!(
            header_values(&headers, "transfer-encoding").as_deref(),
            Some("gzip, chunked foo")
        );
        let long_id = "x".repeat(200);
        headers.insert(
            reqwest::header::HeaderName::from_static("x-request-id"),
            reqwest::header::HeaderValue::from_str(&long_id).unwrap(),
        );
        assert_eq!(
            header_values(&headers, "x-request-id").as_deref(),
            Some(format!("{}...", "x".repeat(128)).as_str())
        );
        assert_eq!(header_values(&headers, "content-encoding"), None);
    }

    #[test]
    fn stateful_responses_body_omits_prefix_on_followup_and_detects_not_found() {
        let req = Request {
            model: "deepseek-ai/DeepSeek-V4.1-Flash-1214-Internal".into(),
            instructions: "You are a coding assistant.".into(),
            input: vec![Item::user_text("turn 1"), Item::user_text("turn 2")],
            tools: vec![json!({"type": "function", "name": "bash"})],
            effort: Some("high".into()),
            thread: Some("thread-1".into()),
            tools_read_only: false,
            force_tools_none: false,
            web_search: None,
        };
        let dialect = Dialect::full();

        // Turn 1: full prefix + store: true, no previous_response_id header.
        let turn1 = req.stateful_body_for(&dialect, None, &[]);
        assert_eq!(turn1["store"], json!(true));
        assert!(turn1.get("previous_response_id").is_none());
        assert!(stateful_headers_for(None).is_empty());
        assert_eq!(turn1["instructions"], json!("You are a coding assistant."));
        assert_eq!(turn1["tools"].as_array().unwrap().len(), 1);

        // Turn 2: delta-only, omitting instructions, tools, and prior history,
        // and emitting x-previous-response-id header alongside JSON field.
        let delta = [Item::user_text("turn 2")];
        let turn2 = req.stateful_body_for(&dialect, Some("resp_v1_c1_abc"), &delta);
        assert_eq!(turn2["store"], json!(true));
        assert_eq!(turn2["previous_response_id"], json!("resp_v1_c1_abc"));
        assert_eq!(
            stateful_headers_for(Some("resp_v1_c1_abc")),
            vec![(PREVIOUS_RESPONSE_ID_HEADER, "resp_v1_c1_abc".to_string())]
        );
        assert!(turn2.get("instructions").is_none());
        assert!(turn2.get("tools").is_none());
        assert!(turn2.get("tool_choice").is_none());
        assert_eq!(turn2["input"].as_array().unwrap().len(), 1);

        assert!(is_previous_response_not_found(
            reqwest::StatusCode::NOT_FOUND,
            r#"{"error":{"code":"previous_response_not_found","message":"gone"}}"#,
        ));
        assert!(!is_previous_response_not_found(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"error":{"code":"previous_response_not_found"}}"#,
        ));
    }
}
