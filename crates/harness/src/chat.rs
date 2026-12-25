//! The Chat Completions wire API (`POST <base>/chat/completions`), which
//! most OpenAI-compatible servers speak.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

use anyhow::Result;
use futures_util::StreamExt;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use tracing::warn;

use crate::{
    backoff::BusyScope,
    dialect::{Dialect, LateToolOutputs},
    item::{
        Content, FunctionCall, FunctionCallTag, Item, Message, MessageTag, Reasoning, ReasoningTag,
        Role,
    },
    responses::{
        Authorizer, Completion, Endpoint, EventSink, ModelEntry, Request, RequestError,
        ResponsesClient, RetryPolicy, Routing, SentResponse, SessionAuth, SharedBackoff, SseFrames,
        StreamDiagnostics, StreamEvent, StreamPhase, Usage, affordable_output, format_http_error,
        http_client_awaiting_headers, quota_error, read_http_error, retry_after, with_retries_with,
    },
    tools::BoxFuture,
};

/// Request parameters a server may refuse by name. Each one refused is left
/// out of that client's later requests.
const OPTIONAL: [&str; 5] = [
    "stream_options",
    "reasoning",
    "reasoning_effort",
    "parallel_tool_calls",
    "prompt_cache_key",
];

/// The `object` of a streamed Chat Completions chunk.
pub const CHUNK: &str = "chat.completion.chunk";

pub struct ChatClient {
    authorizer: Authorizer,
    dialect: Dialect,
    http: reqwest::Client,
    retry: RetryPolicy,
    headers: reqwest::header::HeaderMap,
    refused: Mutex<HashSet<String>>,
    backoff: Option<Arc<SharedBackoff>>,
    provider_name: Option<String>,
}

impl ChatClient {
    pub fn new(endpoint: Endpoint, retry: RetryPolicy) -> Result<Self> {
        Ok(Self {
            authorizer: Authorizer::new(endpoint)?,
            dialect: Dialect::default(),
            http: http_client_awaiting_headers()?,
            retry,
            headers: reqwest::header::HeaderMap::new(),
            refused: Mutex::new(HashSet::new()),
            backoff: None,
            provider_name: None,
        })
    }

    pub fn with_header(mut self, header: Option<&str>) -> Result<Self> {
        if let Some(header) = header {
            let (name, value) = crate::responses::request_header(header)?;
            self.headers.insert(name, value);
        }
        Ok(self)
    }

    pub fn with_header_policy(mut self, policy: crate::responses::HeaderPolicy) -> Result<Self> {
        policy.apply_to(&mut self.headers)?;
        self.authorizer = self.authorizer.with_header_policy(policy);
        Ok(self)
    }

    pub fn with_preflight(mut self, preflight: Option<crate::responses::Preflight>) -> Self {
        self.authorizer = self.authorizer.with_preflight(preflight);
        self
    }

    pub fn with_dialect(mut self, mut dialect: Dialect) -> Self {
        // A routing policy can change the destination after dialect selection.
        dialect.open_router &= self.endpoint().is_open_router();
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

    /// The models `GET <base>/models` lists.
    pub async fn models(&self) -> Result<Vec<ModelEntry>> {
        let url = self.endpoint().url("models");
        crate::auth::list_models(&self.authorizer, &url, || self.http.get(&url)).await
    }

    fn completion_request(&self, body: &Value) -> reqwest::RequestBuilder {
        let mut headers = self.headers.clone();
        if self.dialect.open_router {
            // https://openrouter.ai/docs/app-attribution. No user or thread
            // data, and no extra request. Explicit headers take precedence.
            for (key, value) in [
                ("http-referer", "https://github.com/riverai-org/river-pilot"),
                ("x-openrouter-title", "River Pilot"),
                ("x-openrouter-categories", "programming-app,personal-agent"),
            ] {
                if key == "x-openrouter-title" && headers.contains_key("x-title") {
                    continue;
                }
                headers
                    .entry(key)
                    .or_insert(reqwest::header::HeaderValue::from_static(value));
            }
        }
        self.http
            .post(self.endpoint().url("chat/completions"))
            .headers(headers)
            .json(body)
    }

    async fn send(
        &self,
        body: &Value,
        resends: Option<&AtomicU32>,
    ) -> Result<SentResponse, RequestError> {
        let send = self.authorizer.send(
            "chat/completions",
            || self.completion_request(body),
            resends,
        );
        let sent = tokio::time::timeout(self.retry.first_event_timeout, send)
            .await
            .map_err(|_| {
                retryable(format!(
                    "request to chat/completions timed out waiting {:?} for response headers; provider acceptance is unknown",
                    self.retry.first_event_timeout
                ))
            })??;
        let status = sent.response.status();
        if status.is_success() {
            return Ok(sent);
        }
        let response = sent.response;
        let quota = self.dialect.quota_exhausted(response.headers());
        let after = retry_after(response.headers());
        let repeatable = self.dialect.repeatable(response.headers());
        let error_body = read_http_error(response, self.retry.idle_timeout).await;
        let message = format_http_error(
            "chat/completions",
            status,
            &self.endpoint().base_url,
            &error_body,
            self.retry.idle_timeout,
            "",
        );
        let text = error_body.text.unwrap_or_default();
        if let Some(error) = crate::responses::usage_refusal(&self.dialect, &text) {
            return Err(error);
        }
        if quota {
            return Err(RequestError::Terminal(message));
        }
        if let Some(error) = crate::responses::service_error(status, &text, message.clone(), after)
        {
            return Err(error.unavailable(status, &self.endpoint().base_url, repeatable));
        }
        let error = serde_json::from_str::<Value>(&text)
            .map(|body| body["error"].clone())
            .unwrap_or(Value::Null);
        if error["code"] == "context_length_exceeded"
            || error["metadata"]["error_type"] == "context_length_exceeded"
        {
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
        if quota || quota_error(&text) || matches!(status.as_u16(), 400 | 401 | 403) {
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
        resends: Option<&AtomicU32>,
    ) -> Result<Completion, RequestError> {
        let SentResponse { response, sent_at } = self.send(body, resends).await?;
        let auth_resends = resends.map_or(0, |counter| counter.swap(0, Ordering::Relaxed));
        let routing = Routing::observe(self.endpoint(), body, response.headers())
            .with_attempt(sent_at, auth_resends);
        let _ = sink.send(StreamEvent::Answered(routing)).await;
        let mut diagnostics = StreamDiagnostics::new("chat", self.endpoint(), body, &response);
        let mut stream = response.bytes_stream();
        let mut frames = SseFrames::default();
        let mut state = Chunks::new(&self.dialect, &body["model"]);
        let started_at = tokio::time::Instant::now();
        let mut last_event_at = started_at;
        let mut phase = StreamPhase::FirstEvent;
        let mut deadline = started_at + self.retry.stream_timeout(phase);
        loop {
            if tokio::time::Instant::now() >= deadline {
                return Err(self.retry.stream_timeout_error("", phase));
            }
            let chunk = match tokio::time::timeout_at(deadline, stream.next()).await {
                Err(_) => return Err(self.retry.stream_timeout_error("", phase)),
                Ok(None) => break,
                Ok(Some(Err(error))) => return Err(diagnostics.read_error("", error)),
                Ok(Some(Ok(chunk))) => {
                    diagnostics.record_chunk(chunk.len());
                    chunk
                }
            };
            frames.push(&chunk);
            while let Some(frame) = frames.next_frame()? {
                let data = frame
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(str::trim_start)
                    .collect::<Vec<_>>()
                    .join("\n");
                if data.is_empty() {
                    if self.dialect.progress_keepalives
                        && frame.lines().any(|line| line.starts_with(':'))
                    {
                        deadline = self.retry.keepalive_deadline(deadline, last_event_at);
                    }
                    continue;
                }
                if data == "[DONE]" {
                    return state.finish(sink).await;
                }
                let event: Value = serde_json::from_str(&data).map_err(|error| {
                    RequestError::Terminal(format!("invalid stream chunk JSON: {error}"))
                })?;
                let _ = sink.send(StreamEvent::Raw(event.clone())).await;
                if let Some(refused) =
                    crate::responses::streamed_usage_refusal(&self.dialect, &event)
                {
                    let _ = sink.send(StreamEvent::Failed(refused.to_string())).await;
                    return Err(refused);
                }
                if state.chunk(&event, sink).await? {
                    phase = if state.in_thinking() {
                        StreamPhase::Thinking
                    } else {
                        StreamPhase::Idle
                    };
                    last_event_at = tokio::time::Instant::now();
                    deadline = last_event_at + self.retry.stream_timeout(phase);
                }
            }
        }
        if state.finish_reason.is_some() {
            return state.finish(sink).await;
        }
        Err(retryable(
            "stream ended before the completion finished".to_owned(),
        ))
    }
}

impl ResponsesClient for ChatClient {
    fn stream<'a>(
        &'a self,
        request: &'a Request,
        sink: EventSink,
    ) -> BoxFuture<'a, Result<Completion>> {
        Box::pin(async move {
            // The reply length a refusal said the caller's credit covers,
            // once one has (`affordable_output`).
            let mut affordable: Option<u64> = None;
            let resends = AtomicU32::new(0);
            loop {
                let (mut body, left_out) = crate::images::fit(body(request, &self.dialect)).await?;
                if !left_out.is_empty() {
                    let _ = sink.send(StreamEvent::ImagesLeftOut(left_out)).await;
                }
                if let Some(object) = body.as_object_mut() {
                    for param in self.refused.lock().iter() {
                        object.remove(param);
                    }
                    if let Some(tokens) = affordable {
                        object.insert("max_tokens".to_owned(), json!(tokens));
                    }
                }
                self.dialect.check_size(&body)?;
                let result = with_retries_with(
                    &self.retry,
                    Some(&sink),
                    self.backoff.as_deref(),
                    self.provider_name.as_deref(),
                    &request.model,
                    |_| self.stream_once(&body, &sink, Some(&resends)),
                )
                .await;
                let refused = match result.as_ref().map_err(|error| error.downcast_ref()) {
                    Err(Some(RequestError::UnsupportedParameter { param, .. })) => param.clone(),
                    Err(Some(error)) if affordable.is_none() => {
                        let Some(tokens) = affordable_output(error) else {
                            return result;
                        };
                        warn!(
                            model = %request.model,
                            base_url = %self.endpoint().base_url,
                            tokens,
                            "the credit covers a shorter reply; asking for at most that"
                        );
                        affordable = Some(tokens);
                        continue;
                    }
                    _ => return result,
                };
                let optional = OPTIONAL
                    .iter()
                    .find(|name| refused == **name || refused.starts_with(&format!("{name}.")));
                match optional {
                    Some(name)
                        if body.get(*name).is_some()
                            && self.refused.lock().insert((*name).to_owned()) =>
                    {
                        warn!(
                            model = %request.model,
                            base_url = %self.endpoint().base_url,
                            param = %name,
                            "endpoint refuses an optional parameter; retrying without it"
                        );
                    }
                    _ => return result,
                }
            }
        })
    }
}

/// The Chat Completions body for `request` to a server that reads `dialect`.
pub fn body(request: &Request, dialect: &Dialect) -> Value {
    let mut body = json!({
        "model": request.model,
        "messages": messages(request, dialect),
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    let tools: Vec<Value> = request
        .tools
        .iter()
        .filter(|tool| tool["type"] == "function")
        .map(|tool| {
            let mut function = Map::new();
            for key in ["name", "description", "parameters", "strict"] {
                if let Some(value) = tool.get(key).filter(|value| !value.is_null()) {
                    function.insert(key.to_owned(), value.clone());
                }
            }
            json!({"type": "function", "function": function})
        })
        .collect();
    if !tools.is_empty() {
        body["tools"] = json!(tools);
        body["tool_choice"] = json!(request.tool_choice_for(dialect));
        body["parallel_tool_calls"] = json!(true);
    }
    if let Some(effort) = request
        .effort
        .as_deref()
        .filter(|effort| !effort.is_empty())
    {
        if dialect.open_router {
            body["reasoning"] = json!({"effort": effort});
        } else {
            body["reasoning_effort"] = json!(effort);
        }
    }
    if dialect.chat_cache_key
        && let Some(key) = dialect.cache_key.as_ref().or(request.thread.as_ref())
    {
        body["prompt_cache_key"] = json!(key);
    }
    body
}

/// The conversation as Chat Completions messages. Instructions and leading
/// developer text become the system message; later developer text goes as
/// user text, which every server accepts mid-conversation. A tool call joins
/// the assistant message before it, and its first result follows as a tool
/// message. A later result, or one whose call is gone from the history,
/// travels as user text. Every call an assistant message makes is answered
/// before any other message: what arrived between its results (an image a
/// tool returned, a late result, more assistant text) follows the last of
/// them.
fn messages(request: &Request, dialect: &Dialect) -> Vec<Value> {
    let calls: HashMap<&str, &FunctionCall> = request
        .input
        .iter()
        .filter_map(|item| match item {
            Item::FunctionCall(call) => Some((call.call_id.as_str(), call)),
            _ => None,
        })
        .collect();
    let answers: HashSet<&str> = request
        .input
        .iter()
        .filter_map(|item| match item {
            Item::FunctionCallOutput(output) => Some(output.call_id.as_str()),
            _ => None,
        })
        .collect();
    let mut system = vec![request.instructions.clone()];
    let mut messages: Vec<Value> = Vec::new();
    let mut answered: HashSet<&str> = HashSet::new();
    // Calls of the open batch that have an answer still to come, and the
    // user messages waiting for them.
    let mut awaiting: HashSet<&str> = HashSet::new();
    let mut held: Vec<Value> = Vec::new();
    let mut reasoning = PendingReasoning::default();
    let source = dialect.reasoning_source();
    let user = |messages: &mut Vec<Value>,
                held: &mut Vec<Value>,
                awaiting: &HashSet<&str>,
                message: Value| {
        if awaiting.is_empty() {
            messages.push(message);
        } else {
            held.push(message);
        }
    };
    for item in &request.input {
        // Assistant text and signed reasoning belong together. Before the
        // first tool result they join the calls; after it they must both
        // wait for the rest of the batch, including restored placeholders.
        let hold_reply =
            !awaiting.is_empty() && messages.last().is_some_and(|last| last["role"] == "tool");
        match item {
            Item::Message(message) => match message.role {
                Role::Developer | Role::System if messages.is_empty() => {
                    system.push(text_of(&message.content));
                }
                Role::User | Role::Developer | Role::System => user(
                    &mut messages,
                    &mut held,
                    &awaiting,
                    json!({"role": "user", "content": user_content(&message.content)}),
                ),
                Role::Assistant => {
                    let text = text_of(&message.content);
                    let replies = if hold_reply { &mut held } else { &mut messages };
                    let assistant = open_assistant(replies, &mut reasoning);
                    let content = match assistant["content"].as_str() {
                        Some(previous) if !previous.is_empty() => format!("{previous}{text}"),
                        _ => text,
                    };
                    assistant["content"] = json!(content);
                }
            },
            Item::Reasoning(item) if item.source() == source => {
                if dialect.open_router
                    && let Some(step) = &item.native_step
                    && step["model"] == request.model
                {
                    if let Some(details) = step["reasoning_details"].as_array() {
                        reasoning.details.extend_from_slice(details);
                    } else {
                        reasoning.text.push_str(&item.text());
                    }
                    // A length stop may end the reply before any text or tool
                    // call. Don't move its signature past a continuation prompt.
                    let replies = if hold_reply { &mut held } else { &mut messages };
                    open_assistant(replies, &mut reasoning);
                } else if dialect.reasoning_text {
                    reasoning.text.push_str(&item.text());
                }
            }
            Item::Reasoning(_) | Item::Other(_) => {}
            Item::FunctionCall(call) => {
                if !held.is_empty() {
                    messages.append(&mut held);
                    awaiting.clear();
                }
                let assistant = open_assistant(&mut messages, &mut reasoning);
                let arguments = if call.arguments.trim().is_empty() {
                    "{}".to_owned()
                } else {
                    call.arguments.clone()
                };
                let entry = json!({
                    "id": call.call_id,
                    "type": "function",
                    "function": {"name": call.name, "arguments": arguments},
                });
                match assistant["tool_calls"].as_array_mut() {
                    Some(tool_calls) => tool_calls.push(entry),
                    None => assistant["tool_calls"] = json!([entry]),
                }
                if answers.contains(call.call_id.as_str()) {
                    awaiting.insert(call.call_id.as_str());
                }
            }
            Item::FunctionCallOutput(output) => {
                let call = calls.get(output.call_id.as_str()).copied();
                let first = answered.insert(output.call_id.as_str());
                if call.is_some() && (first || dialect.late_tool_outputs == LateToolOutputs::Tool) {
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": output.call_id,
                        "content": output.output,
                    }));
                    awaiting.remove(output.call_id.as_str());
                    if awaiting.is_empty() {
                        messages.append(&mut held);
                    }
                } else {
                    user(
                        &mut messages,
                        &mut held,
                        &awaiting,
                        json!({"role": "user", "content": output.late_text(call)}),
                    );
                }
            }
        }
    }
    messages.append(&mut held);
    let system = system
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if !system.is_empty() {
        messages.insert(0, json!({"role": "system", "content": system}));
    }
    messages
}

#[derive(Default)]
struct PendingReasoning {
    text: String,
    details: Vec<Value>,
}

/// The assistant message a reply's text or tool call joins. Replay the
/// original signed blocks in preference to the duplicate plaintext stream.
fn open_assistant<'a>(
    messages: &'a mut Vec<Value>,
    reasoning: &mut PendingReasoning,
) -> &'a mut Value {
    if messages
        .last()
        .is_none_or(|last| last["role"] != "assistant")
    {
        messages.push(json!({"role": "assistant", "content": ""}));
    }
    let message = messages
        .last_mut()
        .expect("an assistant message was just ensured");
    let pending = std::mem::take(reasoning);
    if !pending.details.is_empty() {
        if let Some(details) = message["reasoning_details"].as_array_mut() {
            details.extend(pending.details);
        } else {
            message["reasoning_details"] = Value::Array(pending.details);
        }
    } else if !pending.text.is_empty() {
        let mut text = message["reasoning_content"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        text.push_str(&pending.text);
        message["reasoning_content"] = Value::String(text);
    }
    message
}

fn text_of(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|part| match part {
            Content::InputText { text, .. } | Content::OutputText { text, .. } => {
                Some(text.as_str())
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// A user message's content: plain text when it is one text part, else the
/// array of text and image parts.
fn user_content(content: &[Content]) -> Value {
    if let [Content::InputText { text, .. }] = content {
        return json!(text);
    }
    Value::Array(
        content
            .iter()
            .filter_map(|part| match part {
                Content::InputText { text, .. } | Content::OutputText { text, .. } => {
                    Some(json!({"type": "text", "text": text}))
                }
                Content::InputImage { image_url } => {
                    Some(json!({"type": "image_url", "image_url": {"url": image_url}}))
                }
                Content::Other => None,
            })
            .collect(),
    )
}

/// Assemble adjacent deltas of the same reasoning block. A signature can
/// arrive alone, after the last bit of text. Keep separate blocks, opaque
/// checkpoints and any extension fields in the order they came in.
fn push_detail(details: &mut Vec<Value>, next: &Value) {
    let field = match next["type"].as_str() {
        Some("reasoning.text") => Some("text"),
        Some("reasoning.summary") => Some("summary"),
        _ => None,
    };
    if let Some(field) = field
        && let Some(last) = details.last_mut()
        && last["type"] == next["type"]
        && last["signature"].as_str().is_none_or(str::is_empty)
        && ["index", "id"]
            .iter()
            .any(|key| !last[*key].is_null() && last[*key] == next[*key])
        && let Some(fields) = next.as_object()
        && fields.iter().all(|(key, value)| {
            key == field || value.is_null() || last[key].is_null() || &last[key] == value
        })
    {
        for (key, value) in fields {
            if key == field
                && let Some(chunk) = value.as_str()
                && let Value::String(text) = &mut last[key]
            {
                text.push_str(chunk);
            } else if !value.is_null() {
                last[key] = value.clone();
            }
        }
        return;
    }
    details.push(next.clone());
}

/// What a streamed completion has built so far.
struct Chunks {
    id: String,
    source: crate::item::ReasoningSource,
    reasoning: Option<String>,
    open_router_model: Option<Value>,
    details: Vec<Value>,
    text: Option<String>,
    calls: BTreeMap<u64, OpenCall>,
    usage: Usage,
    finish_reason: Option<String>,
}

#[derive(Default)]
struct OpenCall {
    id: String,
    name: String,
    arguments: String,
    announced: bool,
}

impl Chunks {
    fn new(dialect: &Dialect, model: &Value) -> Self {
        Self {
            id: String::new(),
            source: dialect.reasoning_source(),
            reasoning: None,
            open_router_model: dialect.open_router.then(|| model.clone()),
            details: Vec::new(),
            text: None,
            calls: BTreeMap::new(),
            usage: Usage::default(),
            finish_reason: None,
        }
    }

    fn item_id(&self, part: &str) -> String {
        let id = if self.id.is_empty() {
            "chatcmpl"
        } else {
            &self.id
        };
        format!("{id}:{part}")
    }

    fn reasoning_item(&self, text: &str) -> Item {
        Item::Reasoning(Reasoning {
            kind: ReasoningTag::Reasoning,
            id: self.item_id("reasoning"),
            summary: Vec::new(),
            content: if text.is_empty() {
                Vec::new()
            } else {
                vec![json!({"type": "reasoning_text", "text": text})]
            },
            encrypted_content: None,
            native_step: None,
            source: Some(self.source.clone()),
        })
    }

    fn message_item(&self, text: &str) -> Item {
        Item::Message(Message {
            kind: MessageTag::Message,
            role: Role::Assistant,
            content: if text.is_empty() {
                Vec::new()
            } else {
                vec![Content::output_text(text)]
            },
            phase: None,
            native_step: None,
            id: Some(self.item_id("message")),
        })
    }

    fn call_item(call: &OpenCall, finished: bool) -> Item {
        let arguments = if finished && call.arguments.trim().is_empty() {
            "{}".to_owned()
        } else if finished {
            call.arguments.clone()
        } else {
            String::new()
        };
        Item::FunctionCall(FunctionCall {
            kind: FunctionCallTag::FunctionCall,
            call_id: call.id.clone(),
            name: call.name.clone(),
            arguments,
            native_step: None,
            id: Some(call.id.clone()),
        })
    }

    fn in_thinking(&self) -> bool {
        self.reasoning.is_some()
            && self.text.is_none()
            && self.calls.is_empty()
            && self.finish_reason.is_none()
    }

    async fn chunk(&mut self, event: &Value, sink: &EventSink) -> Result<bool, RequestError> {
        let choice = &event["choices"][0];
        if let Some(error) = [&event["error"], &choice["error"]]
            .into_iter()
            .find(|error| !error.is_null())
            .or_else(|| (choice["finish_reason"] == "error").then_some(&Value::Null))
        {
            let message = error["message"]
                .as_str()
                .unwrap_or("completion failed")
                .to_owned();
            let _ = sink.send(StreamEvent::Failed(message.clone())).await;
            return Err(stream_error(error, message));
        }
        if self.id.is_empty()
            && let Some(id) = event["id"].as_str()
        {
            self.id = id.to_owned();
        }
        let mut substantive = false;
        if let Some(usage) = event.get("usage").filter(|usage| usage.is_object()) {
            self.usage = usage_of(usage);
            substantive = true;
        }
        if choice.is_null() {
            return Ok(substantive);
        }
        let delta = &choice["delta"];
        let reasoning = delta["reasoning_content"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| delta["reasoning"].as_str())
            .unwrap_or_default();
        let mut visible = String::new();
        let mut detailed = false;
        if self.open_router_model.is_some() {
            for detail in delta["reasoning_details"].as_array().into_iter().flatten() {
                detailed = true;
                if reasoning.is_empty()
                    && let Some(text) = detail["text"]
                        .as_str()
                        .or_else(|| detail["summary"].as_str())
                {
                    visible.push_str(text);
                }
                push_detail(&mut self.details, detail);
            }
        }
        let reasoning = if reasoning.is_empty() {
            visible.as_str()
        } else {
            reasoning
        };
        if detailed || !reasoning.is_empty() {
            substantive = true;
            if self.reasoning.is_none() {
                self.reasoning = Some(String::new());
                let item = self.reasoning_item("");
                let _ = sink.send(StreamEvent::ItemAdded(item)).await;
            }
            if let Some(text) = &mut self.reasoning {
                text.push_str(reasoning);
            }
            if !reasoning.is_empty() {
                let _ = sink
                    .send(StreamEvent::ReasoningDelta {
                        item_id: self.item_id("reasoning"),
                        delta: reasoning.to_owned(),
                    })
                    .await;
            }
        }
        let content = delta["content"].as_str().unwrap_or_default();
        if !content.is_empty() {
            substantive = true;
            if self.text.is_none() {
                self.text = Some(String::new());
                let item = self.message_item("");
                let _ = sink.send(StreamEvent::ItemAdded(item)).await;
            }
            if let Some(text) = &mut self.text {
                text.push_str(content);
            }
            let _ = sink
                .send(StreamEvent::TextDelta {
                    item_id: self.item_id("message"),
                    delta: content.to_owned(),
                })
                .await;
        }
        for (position, delta) in delta["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            substantive = true;
            let index = delta["index"].as_u64().unwrap_or(position as u64);
            let fallback = format!("{}{index}", self.item_id("call"));
            let call = self.calls.entry(index).or_default();
            if let Some(id) = delta["id"].as_str().filter(|id| !id.is_empty()) {
                call.id = id.to_owned();
            }
            if let Some(name) = delta["function"]["name"].as_str() {
                call.name.push_str(name);
            }
            let arguments = delta["function"]["arguments"].as_str().unwrap_or_default();
            call.arguments.push_str(arguments);
            // The name can arrive before the id. Wait for the real id
            // rather than announcing an item whose id changes mid-stream.
            if !call.announced
                && !call.name.is_empty()
                && (self.open_router_model.is_none() || !call.id.is_empty())
            {
                if call.id.is_empty() {
                    call.id = fallback;
                }
                call.announced = true;
                let item = Self::call_item(call, false);
                let _ = sink.send(StreamEvent::ItemAdded(item)).await;
                if !call.arguments.is_empty() {
                    let _ = sink
                        .send(StreamEvent::ArgumentsDelta {
                            item_id: call.id.clone(),
                            delta: call.arguments.clone(),
                        })
                        .await;
                }
            } else if call.announced && !arguments.is_empty() {
                let _ = sink
                    .send(StreamEvent::ArgumentsDelta {
                        item_id: call.id.clone(),
                        delta: arguments.to_owned(),
                    })
                    .await;
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            substantive = true;
            self.finish_reason = Some(reason.to_owned());
        }
        Ok(substantive)
    }

    async fn finish(mut self, sink: &EventSink) -> Result<Completion, RequestError> {
        let reason = self
            .finish_reason
            .take()
            .ok_or_else(|| retryable("stream ended before the completion finished".to_owned()))?;
        let truncated = match reason.as_str() {
            "length" => true,
            "content_filter" => {
                let message = "the server's content filter stopped the completion".to_owned();
                let _ = sink.send(StreamEvent::Failed(message.clone())).await;
                return Err(RequestError::Terminal(message));
            }
            _ => false,
        };
        let mut items = Vec::new();
        if let Some(text) = self.reasoning.take() {
            let mut item = self.reasoning_item(&text);
            if let Item::Reasoning(reasoning) = &mut item
                && let Some(model) = &self.open_router_model
            {
                let mut step = json!({"model": model});
                if self.details.is_empty() {
                    step["reasoning_content"] = Value::String(text);
                } else {
                    step["reasoning_details"] = Value::Array(std::mem::take(&mut self.details));
                }
                reasoning.native_step = Some(step);
            }
            items.push(item);
        }
        if let Some(text) = self.text.take() {
            items.push(self.message_item(&text));
        }
        let prefix = self.item_id("call");
        for (index, call) in &mut self.calls {
            if call.name.is_empty() {
                return Err(RequestError::Terminal(
                    "the completion named a tool call without a function".to_owned(),
                ));
            }
            if call.id.is_empty() {
                // An upstream behind the router may disallow the colon in
                // our usual fallback. Keep it unique across assistant turns.
                call.id = if self.open_router_model.is_some() {
                    format!("call_{}", uuid::Uuid::new_v4().simple())
                } else {
                    format!("{prefix}{index}")
                };
                let _ = sink
                    .send(StreamEvent::ItemAdded(Self::call_item(call, false)))
                    .await;
            }
            items.push(Self::call_item(call, true));
        }
        for item in &items {
            let _ = sink.send(StreamEvent::ItemDone(item.clone())).await;
        }
        if self.usage.total_tokens == 0 {
            self.usage.total_tokens = self.usage.input_tokens + self.usage.output_tokens;
        }
        let response_id = if self.id.is_empty() {
            "chatcmpl".to_owned()
        } else {
            self.id.clone()
        };
        let _ = sink
            .send(StreamEvent::Completed {
                usage: self.usage.clone(),
                response_id: response_id.clone(),
            })
            .await;
        Ok(Completion {
            items,
            usage: self.usage,
            response_id,
            truncated,
            paused: false,
            account: None,
        })
    }
}

fn usage_of(usage: &Value) -> Usage {
    Usage {
        input_tokens: usage["prompt_tokens"].as_u64().unwrap_or(0),
        cached_input_tokens: usage["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0),
        cache_creation_input_tokens: usage["prompt_tokens_details"]["cache_write_tokens"]
            .as_u64()
            .unwrap_or(0),
        output_tokens: usage["completion_tokens"].as_u64().unwrap_or(0),
        reasoning_output_tokens: usage["completion_tokens_details"]["reasoning_tokens"]
            .as_u64()
            .unwrap_or(0),
        total_tokens: usage["total_tokens"].as_u64().unwrap_or(0),
        web_search_requests: 0,
    }
}

/// Classifies an error a server streamed after accepting the request.
fn stream_error(error: &Value, message: String) -> RequestError {
    let names: Vec<&str> = [
        &error["code"],
        &error["type"],
        &error["metadata"]["error_type"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .collect();
    let numeric = error["code"].as_u64();
    if names.contains(&"context_length_exceeded") {
        RequestError::ContextLimit(message)
    } else if quota_error(&json!({"error": error}).to_string()) {
        RequestError::Terminal(message)
    } else if names.contains(&"overloaded_error") || numeric == Some(529) {
        RequestError::RateLimited {
            message,
            after: None,
            scope: BusyScope::Service,
        }
    } else if names
        .iter()
        .any(|name| matches!(*name, "rate_limit_exceeded" | "rate_limit_error"))
        || numeric == Some(429)
    {
        RequestError::RateLimited {
            message,
            after: None,
            scope: BusyScope::Account,
        }
    } else if names
        .iter()
        .any(|name| matches!(*name, "server_error" | "internal_error" | "api_error"))
        || numeric.is_some_and(|code| (500..600).contains(&code))
    {
        retryable(message)
    } else {
        RequestError::Terminal(message)
    }
}

fn retryable(message: String) -> RequestError {
    RequestError::Retryable {
        message,
        after: None,
    }
}

#[cfg(test)]
#[path = "chat_tests.rs"]
mod tests;
