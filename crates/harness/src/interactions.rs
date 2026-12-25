use std::{
    collections::{BTreeMap, HashSet},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tracing::warn;

use crate::{
    backoff::BusyScope,
    dialect::Dialect,
    item::{
        Content, FunctionCall, FunctionCallTag, Item, Message, MessageTag, Reasoning,
        ReasoningSource, ReasoningTag, Role,
    },
    messages::{IMAGE_LEFT_OUT, LeftOut, Upload, fingerprint},
    responses::{
        Authorizer, Completion, Endpoint, EventSink, ModelEntry, PREVIEW_OUTPUT_TOKENS,
        PREVIEW_STREAM_BYTES, Request, RequestError, ResponsesClient, RetryPolicy, Routing,
        SentResponse, SessionAuth, SharedBackoff, SseFrames, StreamDiagnostics, StreamEvent,
        StreamPhase, Usage, format_http_error, http_client_awaiting_headers, read_http_error,
        retry_after, with_retries_with,
    },
    tools::BoxFuture,
};

pub const API_REVISION: &str = "2026-05-20";
pub const ITEM_PREFIX: &str = "gemini/";

/// A Gemini model, by its name: what the Interactions API serves and what
/// waits longer for its first token.
pub fn is_gemini(model: &str) -> bool {
    model.to_ascii_lowercase().starts_with("gemini-")
}

/// The signature of the thought step sent ahead of a step of function calls
/// that holds no signature from Gemini: another provider's calls, Gemini's
/// own from a response with no thought (a model that did not think), and
/// the second step of a parallel run that repaired results split in two.
/// Gemini 3 and later check the first function call of each step in the
/// current turn (everything after the latest user input), not every call,
/// and refuse the request when it has no thought signature. Google documents
/// that refusal as an HTTP 400; a streamed request gets it as an `error`
/// event (`invalid_request`, "Function call is missing a thought_signature
/// in functionCall parts"). Google documents this value for function calls
/// the API did not generate, such as a trace transferred from another model:
/// it skips the check
/// (https://ai.google.dev/gemini-api/docs/thought-signatures?generate-content=true#faqs).
/// The Interactions API carries the signature on the thought step Gemini
/// streams ahead of its calls
/// (https://ai.google.dev/gemini-api/docs/thinking#signatures), so the
/// dummy goes on a thought step ahead of the calls, where Gemini's own
/// thought would be.
pub const DUMMY_THOUGHT_SIGNATURE: &str = "skip_thought_signature_validator";

/// Whether `step` carries a signature: a signed thought, or a function call
/// that carries its own.
fn signed(step: &Value) -> bool {
    step["signature"]
        .as_str()
        .is_some_and(|signature| !signature.is_empty())
}

fn response_id(item: &Item) -> Option<&str> {
    let id = match item {
        Item::Reasoning(reasoning) if reasoning.source() == ReasoningSource::Gemini => {
            Some(reasoning.id.as_str())
        }
        Item::Message(message) => message.id.as_deref(),
        Item::FunctionCall(call) => call.id.as_deref(),
        _ => None,
    }?;
    id.strip_prefix(ITEM_PREFIX)?
        .rsplit_once('/')
        .map(|(id, _)| id)
}

/// Whether a part reaches Gemini. Gemini rejects a text part whose text is
/// empty ("Missing text in content of type text"), and other providers'
/// turns can leave one in history, so it replays like no part at all.
fn replayed(part: &&Content) -> bool {
    !matches!(part, Content::InputText { text, .. } | Content::OutputText { text, .. } if text.is_empty())
}

/// The step Gemini streamed for its own message, replayed as received.
fn native_step(message: &Message) -> Option<&Value> {
    message
        .id
        .as_deref()
        .is_some_and(|id| id.starts_with(ITEM_PREFIX))
        .then_some(message.native_step.as_ref())
        .flatten()
}

fn content(part: &Content) -> Result<Value> {
    Ok(match part {
        Content::InputText { text, .. } | Content::OutputText { text, .. } => {
            json!({"type":"text","text":text})
        }
        Content::InputImage { image_url } => {
            if let Some(data) = image_url.strip_prefix("data:") {
                match data.split_once(";base64,") {
                    Some((mime, data)) => json!({"type":"image","mime_type":mime,"data":data}),
                    // Sent, it would fail this request and every later one.
                    None => {
                        json!({"type":"text","text":"[An image was here, but it could not be sent: the image is not a base64 data URL]"})
                    }
                }
            } else {
                json!({"type":"image","uri":image_url})
            }
        }
        Content::Other => bail!("Gemini cannot replay an unsupported content block"),
    })
}

fn user_content_with_native_video(parts: &[Content], omit_images: bool) -> Result<Vec<Value>> {
    let mut out = Vec::with_capacity(parts.len() + 1);
    for part in parts.iter().filter(replayed) {
        if let Content::InputText {
            text,
            attached_video: Some(staged_path),
            ..
        } = part
            && !omit_images
            && let Some(native_video) = crate::video::try_load_gemini_video_part(staged_path)
        {
            out.push(json!({"type": "text", "text": text}));
            out.push(native_video);
            continue;
        }
        if omit_images && matches!(part, Content::InputImage { .. }) {
            out.push(json!({"type": "text", "text": IMAGE_LEFT_OUT}));
        } else {
            out.push(content(part)?);
        }
    }
    Ok(out)
}

fn flush_calls(
    pending: &mut Vec<(String, String)>,
    deferred: &mut Vec<Value>,
    steps: &mut Vec<Value>,
) {
    for (id, name) in pending.drain(..) {
        steps.push(json!({"type":"function_result","call_id":id,"name":name,"result":crate::context::RUNNING_PLACEHOLDER,"is_error":false}));
    }
    steps.append(deferred);
}

/// Appended to a user message that comes right after a tool call or result:
/// the model was in the middle of its turn when it arrived. Gemini otherwise
/// keeps to its plan and works through several more tool steps in silence.
pub const COURSE_CORRECTION_NOTE: &str = "This message arrived while you were in the middle of a turn. It is a course correction and takes precedence over your current plan. Before any further tool calls, re-evaluate the plan against it: add, change, or drop steps, and keep unaffected work going. In the same response as your next tool calls, state briefly how you are changing course.";

pub fn input(items: &[Item]) -> Result<Vec<Value>> {
    input_steps(items, true, 0)
}

fn input_steps(
    items: &[Item],
    mark_course_corrections: bool,
    omit_images_through: usize,
) -> Result<Vec<Value>> {
    let mut steps = Vec::new();
    let mut after_tool_step = false;
    let mut pending: Vec<(String, String)> = Vec::new();
    let mut deferred: Vec<Value> = Vec::new();
    let mut receiving_results = false;
    let mut response = None;
    // Whether the model's step under way already holds a signature Gemini
    // gave it. A user input, a function result or another response starts
    // a new step. Decided from the stored items before each call alone, so
    // a request stays a prefix of the next.
    let mut step_signed = false;
    for (index, item) in items.iter().enumerate() {
        // A message with nothing to replay is left out: it neither ends a
        // response nor splits tool results. An assistant message still ends
        // the tool step, since the turn it closed is over.
        if let Item::Message(message) = item
            && native_step(message).is_none()
            && !message.content.iter().any(|part| replayed(&part))
        {
            if message.role == Role::Assistant {
                after_tool_step = false;
            }
            continue;
        }
        let model_item = matches!(
            item,
            Item::FunctionCall(_)
                | Item::Message(Message {
                    role: Role::Assistant,
                    ..
                })
        ) || matches!(
            item,
            Item::Reasoning(reasoning) if reasoning.source() == ReasoningSource::Gemini
        );
        let next = response_id(item);
        let new_response = model_item
            && (receiving_results || (next != response && (next.is_some() || response.is_some())));
        if new_response || matches!(item, Item::Message(message) if message.role != Role::Assistant)
        {
            flush_calls(&mut pending, &mut deferred, &mut steps);
            receiving_results = false;
            step_signed = false;
        }
        if model_item {
            response = next;
        }
        match item {
            Item::Message(message) => {
                let user_text = message.role == Role::User
                    && !message
                        .content
                        .iter()
                        .filter(replayed)
                        .all(|part| matches!(part, Content::InputImage { .. }));
                let course_correction = mark_course_corrections && after_tool_step && user_text;
                if user_text || message.role == Role::Assistant {
                    after_tool_step = false;
                }
                let has_attached_video = message.role == Role::User
                    && message.content.iter().any(|part| {
                        matches!(
                            part,
                            Content::InputText {
                                attached_video: Some(_),
                                ..
                            }
                        )
                    });
                let omit_images = index < omit_images_through
                    && (has_attached_video
                        || message
                            .content
                            .iter()
                            .any(|part| matches!(part, Content::InputImage { .. })));
                if !omit_images && let Some(step) = native_step(message) {
                    steps.push(step.clone());
                    continue;
                }
                let mut content = if message.role == Role::User {
                    user_content_with_native_video(&message.content, omit_images)?
                } else {
                    message
                        .content
                        .iter()
                        .filter(replayed)
                        .map(|part| {
                            if omit_images && matches!(part, Content::InputImage { .. }) {
                                Ok(json!({"type":"text","text":IMAGE_LEFT_OUT}))
                            } else {
                                content(part)
                            }
                        })
                        .collect::<Result<Vec<_>>>()?
                };
                if course_correction {
                    content.push(json!({"type":"text","text":COURSE_CORRECTION_NOTE}));
                }
                steps.push(json!({"type":if message.role == Role::Assistant {"model_output"} else {"user_input"},"content":content}));
            }
            Item::Reasoning(reasoning) if reasoning.source() == ReasoningSource::Gemini => {
                let signature = reasoning
                    .encrypted_content
                    .as_deref()
                    .context("Gemini thought is missing its signature")?;
                let step = reasoning.native_step.clone().unwrap_or_else(
                    || json!({"type":"thought","signature":signature,"summary":reasoning.summary}),
                );
                step_signed |= signed(&step);
                steps.push(step);
                after_tool_step = false;
            }
            Item::FunctionCall(call) => {
                let arguments: Value =
                    serde_json::from_str(&call.arguments).with_context(|| {
                        format!("Invalid arguments in Gemini history for {}", call.call_id)
                    })?;
                let gemini = call
                    .id
                    .as_deref()
                    .is_some_and(|id| id.starts_with(ITEM_PREFIX));
                let step = call.native_step.clone().filter(|_| gemini).unwrap_or_else(
                    || json!({"type":"function_call","id":call.call_id,"name":call.name,"arguments":arguments}),
                );
                if !step_signed
                    && !signed(&step)
                    && steps
                        .last()
                        .is_none_or(|last| last["type"] != "function_call")
                {
                    steps.push(json!({"type":"thought","signature":DUMMY_THOUGHT_SIGNATURE}));
                }
                step_signed |= signed(&step);
                steps.push(step);
                pending.push((call.call_id.clone(), call.name.clone()));
                after_tool_step = true;
            }
            Item::FunctionCallOutput(output) => {
                step_signed = false;
                after_tool_step = true;
                if let Some(index) = pending.iter().position(|(id, _)| id == &output.call_id) {
                    let (id, name) = pending.remove(index);
                    steps.push(json!({"type":"function_result","call_id":id,"name":name,"result":output.output,"is_error":output.is_error}));
                    receiving_results = true;
                    if pending.is_empty() {
                        steps.append(&mut deferred);
                        receiving_results = false;
                    }
                } else {
                    let step = json!({"type":"user_input","content":[{"type":"text","text":format!("Result of tool call {}:\n{}", output.call_id, output.output)}]});
                    if pending.is_empty() {
                        steps.push(step);
                    } else {
                        deferred.push(step);
                        receiving_results = true;
                    }
                }
            }
            Item::Reasoning(_) | Item::Other(_) => {}
        }
    }
    flush_calls(&mut pending, &mut deferred, &mut steps);
    Ok(steps)
}

/// Whether `bytes` is an ISO-BMFF file whose `ftyp` box names a HEIF brand.
fn is_heif_container(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return false;
    }
    let box_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let end = if box_size >= 12 {
        box_size.min(bytes.len())
    } else {
        bytes.len()
    };
    let brand_matches = |brand: &[u8]| {
        matches!(
            brand,
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1" | b"heif"
        )
    };
    brand_matches(&bytes[8..12]) || bytes[16.min(end)..end].chunks_exact(4).any(brand_matches)
}

/// Whether an image of `mime_type` with base64 `data` goes to Gemini as it
/// is: a HEIC/HEIF container, which Gemini reads and the `image` crate does
/// not.
fn keeps_heif(mime_type: &str, data: &str) -> bool {
    matches!(mime_type, "image/heic" | "image/heif")
        && STANDARD
            .decode(data)
            .is_ok_and(|bytes| is_heif_container(&bytes))
}

/// The Interactions API has no setting that offers tools without allowing
/// calls, so a `tools_read_only` request sends none. Such a request, a
/// compaction summary, has no turn for a message to correct.
pub fn body(request: &Request) -> Result<Value> {
    body_omitting_images(request, 0)
}

/// [`body`], with each image in the first `omit_images_through` input items
/// replaced by `IMAGE_LEFT_OUT`; course corrections are decided from the
/// original content.
pub(crate) fn body_omitting_images(request: &Request, omit_images_through: usize) -> Result<Value> {
    body_and_left_out(request, omit_images_through).map(|(body, _)| body)
}

/// `body_omitting_images`, and the images it carries as notes because they
/// cannot be read (`images::image_key`).
pub(crate) fn body_and_left_out(
    request: &Request,
    omit_images_through: usize,
) -> Result<(Value, Vec<u64>)> {
    let mut left_out = Vec::new();
    let mut steps = input_steps(
        &request.input,
        !request.tools_read_only,
        omit_images_through,
    )?;
    for (step_index, step) in steps.iter_mut().enumerate() {
        let Some(parts) = step.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        for (part_index, part) in parts.iter_mut().enumerate() {
            if part["type"] == "image"
                && let Some(data) = part["data"].as_str()
            {
                // The `image` crate does not decode HEIC/HEIF, which Gemini
                // accepts natively. Preserve valid ISO-BMFF HEIC/HEIF containers
                // unchanged (the stalled-upload fallback still bounds oversized
                // requests), and never count them unreadable.
                if part["mime_type"]
                    .as_str()
                    .is_some_and(|mime_type| keeps_heif(mime_type, data))
                {
                    continue;
                }
                match crate::images::checked(data) {
                    Ok((mime_type, resized)) => {
                        part["mime_type"] = json!(mime_type);
                        if let Some(data) = resized {
                            part["data"] = json!(&*data);
                        }
                    }
                    Err(error) => {
                        left_out.push(crate::images::key(data));
                        warn!(
                            step = step_index,
                            part = part_index,
                            error = format!("{error:#}"),
                            "an image in the request cannot be sent; replacing it with a note"
                        );
                        *part = json!({"type":"text","text":format!("[An image was here, but it could not be sent: {error:#}]")});
                    }
                }
            }
        }
    }
    if steps
        .last()
        .is_some_and(|step| matches!(step["type"].as_str(), Some("model_output" | "thought")))
    {
        steps.push(json!({"type":"user_input","content":[{"type":"text","text":"Continue from the conversation above. Inspect any tool results that arrived during your last reply. If no further work or response is needed, end your turn."}]}));
    }
    let tools: Vec<Value> = if request.tools_read_only {
        Vec::new()
    } else {
        request.tools.iter().map(|tool| json!({"type":"function","name":tool["name"],"description":tool["description"],"parameters":tool["parameters"]})).collect()
    };
    let mut body = json!({
        "model":request.model,"system_instruction":request.instructions,"input":steps,
        "tools":tools,"stream":true,"store":false,"response_format":{"type":"text"},
        "generation_config":{"thinking_summaries":"auto"}
    });
    // The effort arrives as one the model takes (`Dialect::effort`, with the
    // model's own efforts), so each of the API's levels goes as it is: `xhigh`
    // only reaches a model that thinks at it. The API has no level above
    // `xhigh`, so a `max` some dialect lists goes as `high`, as it always did,
    // which every thinking Gemini takes.
    if let Some(effort) = request
        .effort
        .as_deref()
        .filter(|effort| !effort.is_empty())
    {
        let level = match effort {
            "minimal" | "low" | "medium" | "high" | "xhigh" => effort,
            "max" => "high",
            _ => bail!("Unsupported Gemini thinking level: {effort}"),
        };
        body["generation_config"]["thinking_level"] = json!(level);
    }
    Ok((body, left_out))
}

fn image_parts(body: &Value) -> usize {
    body["input"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|step| step["content"].as_array())
        .flatten()
        .filter(|part| {
            matches!(part["type"].as_str(), Some("image" | "video")) && part["data"].is_string()
        })
        .count()
}

pub struct InteractionsClient {
    authorizer: Authorizer,
    dialect: Dialect,
    http: reqwest::Client,
    retry: RetryPolicy,
    headers: reqwest::header::HeaderMap,
    /// Set once a request was too large to send in time and went through
    /// without its images: later requests of the same history leave the same
    /// images out from the start, and send any image added since.
    left_out: Mutex<Option<LeftOut>>,
    backoff: Option<Arc<SharedBackoff>>,
    provider_name: Option<String>,
}

impl InteractionsClient {
    pub fn new(endpoint: Endpoint, retry: RetryPolicy) -> Result<Self> {
        Ok(Self {
            authorizer: Authorizer::new(endpoint)?,
            dialect: Dialect::default(),
            http: http_client_awaiting_headers()?,
            retry,
            headers: reqwest::header::HeaderMap::new(),
            left_out: Mutex::new(None),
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

    /// The models `GET <base>/models` lists that generate content, each
    /// owned by no one in particular.
    pub async fn models(&self) -> Result<Vec<ModelEntry>> {
        tokio::time::timeout(Duration::from_secs(30), async {
            let mut models = Vec::new();
            let mut page = String::new();
            for _ in 0..100 {
                let mut url = reqwest::Url::parse(&self.endpoint().url("models"))
                    .context("Invalid Interactions endpoint URL")?;
                url.query_pairs_mut().append_pair("pageSize", "1000");
                if !page.is_empty() {
                    url.query_pairs_mut().append_pair("pageToken", &page);
                }
                let response = self
                    .authorizer
                    .fetch("models", || {
                        self.http
                            .get(url.clone())
                            .header("Api-Revision", API_REVISION)
                            .timeout(Duration::from_secs(20))
                    })
                    .await
                    .context("Listing Interactions models")?;
                let (text, max_request_bytes) =
                    crate::auth::read_listing_body(response, url.as_str(), "Interactions models")
                        .await?;
                let body: Value =
                    serde_json::from_str(&text).context("Decoding Interactions models")?;
                for model in body["models"]
                    .as_array()
                    .context("Interactions model list has no models array")?
                {
                    let name = model["name"]
                        .as_str()
                        .context("Interactions model has no name")?;
                    let id = name.strip_prefix("models/").unwrap_or(name);
                    if model["supportedGenerationMethods"]
                        .as_array()
                        .is_some_and(|methods| {
                            methods.iter().any(|method| method == "generateContent")
                        })
                    {
                        models.push(ModelEntry {
                            id: id.to_owned(),
                            max_request_bytes,
                            ..ModelEntry::default()
                        });
                    }
                }
                page = body["nextPageToken"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                if page.is_empty() {
                    return Ok(models);
                }
            }
            bail!("Interactions model catalog exceeded 100 pages")
        })
        .await
        .context("Timed out listing Interactions models after 30 seconds")?
    }

    /// A single stateless, text-only request. Share the native decoder without retries
    /// or publishing the preview's steps to a conversation.
    pub async fn preview_text(
        &self,
        model: &str,
        instructions: &str,
        input: String,
    ) -> Result<Option<String>> {
        let mut body = body(&Request::preview(model, instructions, input))?;
        body["generation_config"]["thinking_summaries"] = json!("none");
        body["generation_config"]["max_output_tokens"] = json!(PREVIEW_OUTPUT_TOKENS);
        let (sink, events) = tokio::sync::mpsc::channel(1);
        drop(events);
        let done = self
            .stream_once(
                &body,
                &sink,
                &Mutex::new(None),
                &AtomicBool::new(false),
                Some(PREVIEW_STREAM_BYTES),
                None,
            )
            .await?;
        Ok(done.preview_text())
    }

    async fn stream_once(
        &self,
        body: &Value,
        sink: &EventSink,
        output_error: &Mutex<Option<String>>,
        stalled: &AtomicBool,
        mut byte_budget: Option<usize>,
        resends: Option<&AtomicU32>,
    ) -> Result<Completion, RequestError> {
        let url = self.endpoint().url("interactions");
        let upload = match image_parts(body) {
            0 => None,
            images => {
                let bytes: Arc<[u8]> = serde_json::to_vec(body)
                    .map_err(|error| {
                        RequestError::Terminal(format!("encoding the request: {error}"))
                    })?
                    .into();
                let upload = Upload {
                    size: bytes.len(),
                    images,
                    handed_over: Arc::default(),
                };
                Some((upload, bytes))
            }
        };
        let started = Instant::now();
        let build = || {
            let request = self
                .http
                .post(&url)
                .header("Api-Revision", API_REVISION)
                .headers(self.headers.clone());
            match &upload {
                Some((upload, bytes)) => request
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .header(reqwest::header::CONTENT_LENGTH, upload.size)
                    .body(upload.body(Arc::clone(bytes))),
                None => request.json(body),
            }
        };
        // A preview (one with a byte budget) is sent once: a rejected
        // sign-in is not refreshed for it. Vertex sends no response headers
        // until the model starts answering, which a large uncached prompt can
        // take minutes to do: `first_byte_timeout`, not `idle_timeout`, bounds
        // that wait, and a missed first byte is an answered retry.
        let send = async {
            if byte_budget.is_some() {
                self.authorizer.send_once("interactions", build).await
            } else {
                self.authorizer
                    .send_described(
                        build,
                        |error| match &upload {
                            Some((upload, _)) if error.is_timeout() && !error.is_connect() => {
                                stalled.store(upload.unfinished(), Ordering::Relaxed);
                                format!(
                                    "request to interactions failed: no reply began within {}s of sending {upload}",
                                    started.elapsed().as_secs()
                                )
                            }
                            _ => format!("request to interactions failed: {error}"),
                        },
                        resends,
                    )
                    .await
            }
        };
        let SentResponse { response, sent_at } =
            tokio::time::timeout(self.retry.first_byte_timeout, send)
                .await
                .map_err(|_| {
                    let message = match &upload {
                        Some((upload, _)) => {
                            stalled.store(upload.unfinished(), Ordering::Relaxed);
                            format!(
                                "Gemini sent no response headers within {:?} of sending {upload}",
                                self.retry.first_byte_timeout
                            )
                        }
                        None => format!(
                            "Gemini sent no response headers within {:?}",
                            self.retry.first_byte_timeout
                        ),
                    };
                    retryable(message)
                })??;
        let status = response.status();
        if !status.is_success() {
            if byte_budget.is_some() {
                tracing::info!(
                    http_status = status.as_u16(),
                    "next-message preview rejected"
                );
                return Err(terminal(format!("HTTP {status}")));
            }
            let mut upload_stalled = false;
            let late = match &upload {
                Some((upload, _)) if status == reqwest::StatusCode::REQUEST_TIMEOUT => {
                    upload_stalled = upload.unfinished();
                    stalled.store(upload_stalled, Ordering::Relaxed);
                    format!(" (sending {upload})")
                }
                _ => String::new(),
            };
            let header_after = retry_after(response.headers());
            let repeatable = self.dialect.repeatable(response.headers());
            let quota = self.dialect.quota_exhausted(response.headers());
            let error_body = read_http_error(response, self.retry.idle_timeout).await;
            let after = header_after.or_else(|| {
                error_body
                    .text
                    .as_deref()
                    .and_then(|text| serde_json::from_str::<Value>(text).ok())
                    .and_then(|body| retry_delay(&body["error"]))
            });
            let message = format_http_error(
                "Gemini interactions",
                status,
                &self.endpoint().base_url,
                &error_body,
                self.retry.idle_timeout,
                &late,
            );
            let text = error_body.text.unwrap_or_default();
            if let Some(error) = crate::responses::usage_refusal(&self.dialect, &text) {
                return Err(error);
            }
            if upload_stalled {
                return Err(RequestError::Retryable { message, after });
            }
            if !quota
                && let Some(error) =
                    crate::responses::service_error(status, &text, message.clone(), after)
            {
                return Err(error.unavailable(status, &self.endpoint().base_url, repeatable));
            }
            if serde_json::from_str::<Value>(&text)
                .is_ok_and(|body| over_input_limit(&body["error"]))
            {
                return Err(RequestError::ContextLimit(message));
            }
            return Err(if quota {
                RequestError::Terminal(message)
            } else {
                RequestError::from_status(status, &text, message, after, &self.endpoint().base_url)
                    .unavailable(status, &self.endpoint().base_url, repeatable)
            });
        }
        let auth_resends = resends.map_or(0, |counter| counter.swap(0, Ordering::Relaxed));
        let routing = Routing::observe(self.endpoint(), body, response.headers())
            .with_attempt(sent_at, auth_resends);
        let _ = sink.send(StreamEvent::Answered(routing)).await;
        let mut diagnostics =
            StreamDiagnostics::new("interactions", self.endpoint(), body, &response);
        let mut stream = response.bytes_stream();
        let mut frames = SseFrames::default();
        let mut state = Steps::default();
        let mut first_event_deadline =
            Some(tokio::time::Instant::now() + self.retry.first_event_timeout);
        // Gemini's events carry no phase to time as the other clients do, so
        // a started stream with no step progress for the longest silence any
        // request tolerates counts as stalled; keepalive bytes and status
        // updates do not reset it.
        let silence = self.retry.max_silence();
        let mut stalled_at = tokio::time::Instant::now() + silence;
        loop {
            let deadline = first_event_deadline.unwrap_or(stalled_at);
            let stalled = || match first_event_deadline {
                Some(_) => self
                    .retry
                    .stream_timeout_error("Gemini ", StreamPhase::FirstEvent),
                None => retryable(format!(
                    "Gemini stream idle for {silence:?} with no step progress"
                )),
            };
            if tokio::time::Instant::now() >= deadline {
                return Err(stalled());
            }
            let chunk = tokio::time::timeout_at(deadline, stream.next())
                .await
                .map_err(|_| stalled())?;
            let Some(chunk) = chunk else { break };
            let chunk = chunk.map_err(|error| diagnostics.read_error("Gemini ", error))?;
            diagnostics.record_chunk(chunk.len());
            frames.push_bounded(&chunk, &mut byte_budget)?;
            while let Some(frame) = frames.next_frame()? {
                let data = frame
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(str::trim_start)
                    .collect::<Vec<_>>()
                    .join("\n");
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                let event: Value = serde_json::from_str(&data).map_err(terminal)?;
                let _ = sink.send(StreamEvent::Raw(event.clone())).await;
                if let Some(refused) =
                    crate::responses::streamed_usage_refusal(&self.dialect, &event)
                {
                    let _ = sink.send(StreamEvent::Failed(refused.to_string())).await;
                    return Err(refused);
                }
                let result = state.event(&event, sink).await;
                if let Some(error) = state.output_error.take() {
                    *output_error.lock() = Some(error);
                }
                if let Some(completion) = result? {
                    return Ok(completion);
                }
                let kind = event["event_type"].as_str();
                if kind == Some("step.start") {
                    first_event_deadline = None;
                }
                if matches!(kind, Some("step.start" | "step.delta" | "step.stop")) {
                    stalled_at = tokio::time::Instant::now() + silence;
                }
            }
        }
        Err(retryable(
            "Gemini stream ended before interaction.completed".into(),
        ))
    }
}

impl ResponsesClient for InteractionsClient {
    fn stream<'a>(
        &'a self,
        request: &'a Request,
        sink: EventSink,
    ) -> BoxFuture<'a, Result<Completion>> {
        Box::pin(async move {
            let known = *self.left_out.lock();
            let (body, left_out, confirmed) = {
                let request = request.clone();
                tokio::task::spawn_blocking(move || {
                    let confirmed = known.filter(|known| {
                        known.through <= request.input.len()
                            && known.fingerprint == fingerprint(&request.input[..known.through])
                    });
                    let through = confirmed.map_or(0, |known| known.through);
                    body_and_left_out(&request, through)
                        .map(|(body, left_out)| (body, left_out, confirmed))
                })
                .await
                .context("preparing Interactions API request")??
            };
            if !left_out.is_empty() {
                let _ = sink.send(StreamEvent::ImagesLeftOut(left_out)).await;
            }
            self.dialect.check_size(&body)?;
            let (body, lean, stalled, output_error, resends) = (
                &body,
                &OnceLock::new(),
                &AtomicBool::new(false),
                &Mutex::new(None),
                &AtomicU32::new(0),
            );
            let sink = &sink;
            let result = with_retries_with(
                &self.retry,
                Some(sink),
                self.backoff.as_deref(),
                self.provider_name.as_deref(),
                &request.model,
                |_| async move {
                    let sent = lean.get().unwrap_or(body);
                    let prior_output_error = output_error.lock().clone();
                    let result = match prior_output_error {
                        None => {
                            self.stream_once(sent, sink, output_error, stalled, None, Some(resends))
                                .await
                        }
                        Some(error) => {
                            let mut with_note = sent.clone();
                            if let Some(input) = with_note["input"].as_array_mut() {
                                input.push(json!({"type":"user_input","content":[{"type":"text","text":format!("Your previous attempt at this response failed with this error, so it was discarded: {error}")}]}));
                            }
                            self.dialect.check_size(&with_note)?;
                            self.stream_once(
                                &with_note,
                                sink,
                                output_error,
                                stalled,
                                None,
                                Some(resends),
                            )
                            .await
                        }
                    };
                    if result.is_err() && stalled.swap(false, Ordering::Relaxed) {
                        let request_clone = request.clone();
                        let stripped = tokio::task::spawn_blocking(move || {
                            body_omitting_images(&request_clone, request_clone.input.len())
                        })
                        .await
                        .map_err(|error| RequestError::Terminal(format!("{error:#}")))?
                        .map_err(|error| RequestError::Terminal(format!("{error:#}")))?;
                        warn!(
                            model = %request.model,
                            images = image_parts(sent),
                            "a request was too large to send in time; sending it again without its images"
                        );
                        let _ = lean.set(stripped);
                    }
                    result
                },
            )
            .await;
            *self.left_out.lock() = match (&result, lean.get()) {
                (Ok(_), Some(_)) => Some(LeftOut {
                    through: request.input.len(),
                    fingerprint: fingerprint(&request.input),
                }),
                _ => confirmed,
            };
            result
        })
    }
}

fn annotate(part: &mut Value, delta: &Value) -> Result<(), RequestError> {
    let Some(annotations) = delta["annotations"].as_array() else {
        return Ok(());
    };
    if part["annotations"].is_null() {
        part["annotations"] = json!([]);
    }
    part["annotations"]
        .as_array_mut()
        .ok_or_else(|| terminal("text annotations is not an array"))?
        .extend(annotations.iter().cloned());
    Ok(())
}

/// Gemini's refusal of a request over the model's input limit, streamed as an
/// `invalid_request` error or answered as an HTTP 400 `INVALID_ARGUMENT`. It
/// has no code of its own, so its fixed API message is what tells it apart
/// from other invalid requests, as Anthropic's "prompt is too long" does in
/// `messages.rs`. Classed as `ContextLimit`, the coordinator compacts and
/// retries instead of failing every later turn on the same history.
fn over_input_limit(error: &Value) -> bool {
    error["message"]
        .as_str()
        .is_some_and(|message| message.contains("exceeds the maximum number of tokens allowed"))
}

fn terminal(error: impl std::fmt::Display) -> RequestError {
    RequestError::Terminal(format!("Gemini interactions: {error}"))
}

fn retryable(message: String) -> RequestError {
    RequestError::Retryable {
        message,
        after: None,
    }
}

fn has_detail(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        _ => true,
    }
}

fn interaction_failed(event: &Value) -> RequestError {
    let detail = [
        &event["error"],
        &event["interaction"]["errors"],
        &event["interaction"]["error"],
        &event["errors"],
    ]
    .into_iter()
    .find(|value| has_detail(value));
    let message = match detail {
        Some(detail) => format!("Gemini interactions: interaction failed: {detail}"),
        None => "Gemini interactions: interaction failed".into(),
    };
    warn!(
        event_type = event["event_type"].as_str(),
        detail = detail.map(ToString::to_string),
        "{message}"
    );
    retryable(message)
}

/// The `retryDelay` of a `google.rpc.RetryInfo` in a Gemini error's
/// `details`, such as `"30s"` or `"1.5s"`.
fn retry_delay(error: &Value) -> Option<Duration> {
    error["details"].as_array()?.iter().find_map(|detail| {
        let seconds = detail["retryDelay"].as_str()?.strip_suffix('s')?;
        Duration::try_from_secs_f64(seconds.parse().ok()?).ok()
    })
}

#[derive(Default)]
pub(super) struct Steps {
    id: String,
    remote_id: Option<String>,
    open: BTreeMap<u64, OpenStep>,
    items: BTreeMap<u64, Item>,
    /// `function_call` ids that closed without any `arguments_delta` and only
    /// an empty `{}` placeholder in `step.start`, so an `incomplete` response
    /// leaves a final such call unrunnable instead of executing `{}`.
    empty_calls: HashSet<String>,
    /// The model's output was unusable, such as a function call that is not
    /// valid JSON. The retry tells the model why, as Google advises.
    output_error: Option<String>,
}

struct OpenStep {
    step: Value,
    arguments: String,
}

impl OpenStep {
    fn item(&self, id: String, finished: bool) -> Result<Item, RequestError> {
        Ok(match self.step["type"].as_str() {
            Some("thought") => Item::Reasoning(Reasoning {
                kind: ReasoningTag::Reasoning,
                content: Vec::new(),
                source: Some(ReasoningSource::Gemini),
                id,
                summary: self.step["summary"].as_array().cloned().unwrap_or_default(),
                encrypted_content: self.step["signature"].as_str().map(str::to_owned),
                native_step: finished.then(|| self.step.clone()),
            }),
            Some("model_output") => Item::Message(Message {
                kind: MessageTag::Message,
                role: Role::Assistant,
                phase: None,
                id: Some(id),
                native_step: finished.then(|| self.step.clone()),
                content: self.step["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|part| match part["type"].as_str() {
                        Some("text") => Ok(Content::output_text(
                            part["text"]
                                .as_str()
                                .ok_or_else(|| terminal("text block has no text"))?,
                        )),
                        _ => Err(terminal("unsupported Gemini model output content")),
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            }),
            Some("function_call") => {
                let arguments = if !finished
                    && self.arguments.is_empty()
                    && self.step["arguments"]
                        .as_object()
                        .is_some_and(|arguments| arguments.is_empty())
                {
                    String::new()
                } else if self.arguments.is_empty() {
                    self.step["arguments"].to_string()
                } else {
                    self.arguments.clone()
                };
                Item::FunctionCall(FunctionCall {
                    kind: FunctionCallTag::FunctionCall,
                    call_id: self.step["id"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .ok_or_else(|| terminal("function call has no id"))?
                        .to_owned(),
                    name: self.step["name"]
                        .as_str()
                        .filter(|name| !name.is_empty())
                        .ok_or_else(|| terminal("function call has no name"))?
                        .to_owned(),
                    native_step: if finished {
                        let mut step = self.step.clone();
                        step["arguments"] = serde_json::from_str::<Value>(&arguments)
                            .ok()
                            .filter(Value::is_object)
                            .unwrap_or_else(|| json!({}));
                        Some(step)
                    } else {
                        None
                    },
                    arguments,
                    id: Some(id),
                })
            }
            _ => return Err(terminal("unsupported Gemini step type")),
        })
    }
}

impl Steps {
    fn close(&mut self, index: u64, open: OpenStep) -> Result<Item, RequestError> {
        let is_empty_call = open.step["type"] == "function_call"
            && open.arguments.is_empty()
            && open.step["arguments"]
                .as_object()
                .is_some_and(|arguments| arguments.is_empty());
        let item = open.item(format!("{ITEM_PREFIX}{}/{index}", self.id), true)?;
        if is_empty_call && let Item::FunctionCall(call) = &item {
            self.empty_calls.insert(call.call_id.clone());
        }
        self.items.insert(index, item.clone());
        Ok(item)
    }

    /// Drops thinking the cut left unsigned and empty assistant steps, clears
    /// any non-object partial call arguments, and blanks a final call cut off
    /// before its first arguments delta so the coordinator marks it cut off
    /// instead of running `{}`.
    fn truncate(&mut self) {
        // Check the original final step before pruning trailing empty/unsigned
        // steps, so an earlier completed zero-argument call is not misclassified
        // as the cut-off step.
        if let Some(Item::FunctionCall(call)) = self.items.values_mut().next_back()
            && self.empty_calls.contains(&call.call_id)
        {
            call.arguments.clear();
            if let Some(step) = &mut call.native_step {
                step["arguments"] = json!({});
            }
        }
        self.items.retain(|_, item| match item {
            Item::Reasoning(reasoning) => !reasoning
                .encrypted_content
                .as_deref()
                .is_none_or(str::is_empty),
            Item::Message(message) => !message.content.is_empty(),
            _ => true,
        });
        for item in self.items.values_mut() {
            if let Item::FunctionCall(call) = item
                && serde_json::from_str::<Value>(&call.arguments)
                    .ok()
                    .is_none_or(|value| !value.is_object())
            {
                call.arguments.clear();
                if let Some(step) = &mut call.native_step {
                    step["arguments"] = json!({});
                }
            }
        }
    }

    pub(super) async fn event(
        &mut self,
        event: &Value,
        sink: &EventSink,
    ) -> Result<Option<Completion>, RequestError> {
        match event["event_type"].as_str() {
            Some("interaction.created") => {
                if !self.id.is_empty() {
                    return Err(terminal("duplicate interaction.created"));
                }
                self.remote_id = event["interaction"]["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned);
                self.id = self
                    .remote_id
                    .clone()
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            }
            Some("step.start") => {
                let index = event["index"]
                    .as_u64()
                    .ok_or_else(|| terminal("step.start has no index"))?;
                if self.id.is_empty()
                    || self.open.contains_key(&index)
                    || self.items.contains_key(&index)
                {
                    return Err(terminal("invalid step.start ordering"));
                }
                let mut step = event["step"].clone();
                match step["type"].as_str() {
                    Some("model_output") => {
                        if step["content"].is_null() {
                            step["content"] = json!([]);
                        }
                    }
                    Some("thought") => {
                        if step["summary"].is_null() {
                            step["summary"] = json!([]);
                        }
                    }
                    Some("function_call") => {}
                    _ => return Err(terminal(format!("unsupported step: {}", step["type"]))),
                }
                let open = OpenStep {
                    step,
                    arguments: String::new(),
                };
                let _ = sink
                    .send(StreamEvent::ItemAdded(
                        open.item(format!("{ITEM_PREFIX}{}/{index}", self.id), false)?,
                    ))
                    .await;
                self.open.insert(index, open);
            }
            Some("step.delta") => {
                let index = event["index"]
                    .as_u64()
                    .ok_or_else(|| terminal("step.delta has no index"))?;
                let open = self
                    .open
                    .get_mut(&index)
                    .ok_or_else(|| terminal("step.delta without step.start"))?;
                let delta = &event["delta"];
                let item_id = format!("{ITEM_PREFIX}{}/{index}", self.id);
                let streamed = match (open.step["type"].as_str(), delta["type"].as_str()) {
                    (Some("model_output"), Some("text")) => {
                        let text = delta["text"]
                            .as_str()
                            .ok_or_else(|| terminal("text delta has no text"))?
                            .to_owned();
                        let parts = open.step["content"]
                            .as_array_mut()
                            .ok_or_else(|| terminal("model_output content is not an array"))?;
                        if let Some(last) = parts.last_mut().filter(|part| part["type"] == "text") {
                            let merged =
                                format!("{}{}", last["text"].as_str().unwrap_or_default(), text);
                            last["text"] = json!(merged);
                            annotate(last, delta)?;
                        } else {
                            parts.push(delta.clone());
                        }
                        Some(StreamEvent::TextDelta {
                            item_id,
                            delta: text,
                        })
                    }
                    (Some("thought"), Some("thought_summary")) => {
                        let part = delta["content"].clone();
                        let text = part["text"].as_str().unwrap_or_default().to_owned();
                        open.step["summary"]
                            .as_array_mut()
                            .ok_or_else(|| terminal("thought summary is not an array"))?
                            .push(part);
                        Some(StreamEvent::ReasoningDelta {
                            item_id,
                            delta: text,
                        })
                    }
                    (Some("thought"), Some("thought_signature")) => {
                        let signature = delta["signature"]
                            .as_str()
                            .ok_or_else(|| terminal("thought_signature delta has no signature"))?;
                        open.step["signature"] = json!(signature);
                        None
                    }
                    (Some("function_call"), Some("arguments_delta")) => {
                        let text = delta["arguments"]
                            .as_str()
                            .ok_or_else(|| terminal("arguments_delta has no arguments"))?
                            .to_owned();
                        open.arguments.push_str(&text);
                        Some(StreamEvent::ArgumentsDelta {
                            item_id,
                            delta: text,
                        })
                    }
                    (Some("model_output"), Some("text_annotation_delta")) => {
                        if let Some(last) = open.step["content"]
                            .as_array_mut()
                            .and_then(|parts| parts.last_mut())
                            .filter(|part| part["type"] == "text")
                        {
                            annotate(last, delta)?;
                        }
                        None
                    }
                    // A call's arguments come only in `arguments_delta`: one
                    // that came otherwise would leave the call to run with
                    // part of its arguments, so the turn ends instead.
                    (Some("function_call"), delta_type) => {
                        return Err(terminal(format!(
                            "unsupported delta {delta_type:?} for a function call; its arguments may be incomplete"
                        )));
                    }
                    (step_type, delta_type) => {
                        warn!(
                            ?step_type,
                            ?delta_type,
                            "Gemini interactions: ignoring unsupported step.delta; any content it carried is missing from the reply"
                        );
                        None
                    }
                };
                if let Some(event) = streamed {
                    let _ = sink.send(event).await;
                }
            }
            Some("step.stop") => {
                let index = event["index"]
                    .as_u64()
                    .ok_or_else(|| terminal("step.stop has no index"))?;
                let open = self
                    .open
                    .remove(&index)
                    .ok_or_else(|| terminal("step.stop without step.start"))?;
                let item = self.close(index, open)?;
                let _ = sink.send(StreamEvent::ItemDone(item)).await;
            }
            Some("interaction.completed") => {
                let interaction = &event["interaction"];
                let remote_id = interaction["id"].as_str().filter(|id| !id.is_empty());
                if self.id.is_empty()
                    || self
                        .remote_id
                        .as_deref()
                        .is_some_and(|id| remote_id != Some(id))
                {
                    return Err(terminal(
                        "interaction.completed before all steps stopped or with incorrect id",
                    ));
                }
                let truncated = match interaction["status"].as_str() {
                    Some("completed" | "requires_action") => false,
                    Some("incomplete") => true,
                    Some("failed") => return Err(interaction_failed(event)),
                    _ => {
                        return Err(terminal(format!(
                            "interaction stopped with status {}",
                            interaction["status"]
                        )));
                    }
                };
                if truncated {
                    for (index, open) in std::mem::take(&mut self.open) {
                        let item = self.close(index, open)?;
                        let _ = sink.send(StreamEvent::ItemDone(item)).await;
                    }
                    self.truncate();
                } else {
                    if !self.open.is_empty() {
                        return Err(terminal(
                            "interaction.completed before all steps stopped or with incorrect id",
                        ));
                    }
                    for item in self.items.values() {
                        match item {
                            Item::Reasoning(reasoning)
                                if reasoning
                                    .encrypted_content
                                    .as_deref()
                                    .is_none_or(str::is_empty) =>
                            {
                                return Err(terminal("thought completed without a signature"));
                            }
                            Item::FunctionCall(call) => {
                                let value: Value =
                                    serde_json::from_str(&call.arguments).map_err(terminal)?;
                                if !value.is_object() {
                                    return Err(terminal("function arguments must be an object"));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let calls: Vec<&str> = self
                    .items
                    .values()
                    .filter_map(|item| match item {
                        Item::FunctionCall(call) => Some(call.call_id.as_str()),
                        _ => None,
                    })
                    .collect();
                if calls.iter().copied().collect::<HashSet<_>>().len() != calls.len() {
                    return Err(terminal("duplicate function call id"));
                }
                if !truncated && (interaction["status"] == "requires_action") != !calls.is_empty() {
                    return Err(terminal("interaction status does not match function calls"));
                }
                let value = &interaction["usage"];
                let reasoning = value["total_thought_tokens"].as_u64().unwrap_or(0);
                let usage = Usage {
                    input_tokens: value["total_input_tokens"].as_u64().unwrap_or(0)
                        + value["total_tool_use_tokens"].as_u64().unwrap_or(0),
                    cached_input_tokens: value["total_cached_tokens"].as_u64().unwrap_or(0),
                    output_tokens: value["total_output_tokens"].as_u64().unwrap_or(0) + reasoning,
                    reasoning_output_tokens: reasoning,
                    total_tokens: value["total_tokens"].as_u64().unwrap_or(0),
                    ..Usage::default()
                };
                let _ = sink
                    .send(StreamEvent::Completed {
                        usage: usage.clone(),
                        response_id: self.id.clone(),
                    })
                    .await;
                return Ok(Some(Completion {
                    items: std::mem::take(&mut self.items).into_values().collect(),
                    usage,
                    response_id: self.id.clone(),
                    truncated,
                    paused: false,
                    account: None,
                }));
            }
            Some("interaction.status_update") => match event["status"].as_str() {
                Some("failed") => return Err(interaction_failed(event)),
                Some("cancelled") => {
                    return Err(terminal(format!("interaction status {}", event["status"])));
                }
                _ => {}
            },
            Some("error") => {
                let error = &event["error"];
                let message = format!("Gemini stream error: {error}");
                let code = error["code"].as_str();
                let rate_limited = error["code"] == 429
                    || error["status"] == "RESOURCE_EXHAUSTED"
                    || matches!(
                        code,
                        Some("rate_limit_exceeded" | "resource_exhausted" | "too_many_requests")
                    );
                let transient = error["code"].as_u64().is_some_and(|code| code >= 500)
                    || matches!(
                        error["status"].as_str(),
                        Some("UNAVAILABLE" | "INTERNAL" | "DEADLINE_EXCEEDED")
                    )
                    || matches!(
                        code,
                        Some(
                            "api_error"
                                | "bad_gateway"
                                | "deadline_exceeded"
                                | "gateway_timeout"
                                | "internal_error"
                                | "internal_server_error"
                                | "service_unavailable"
                        )
                    );
                let unusable_output = matches!(
                    code,
                    Some(
                        "malformed_function_call"
                            | "malformed_response"
                            | "malformed_tool_call"
                            | "unexpected_tool_call"
                            | "too_many_tool_calls"
                    )
                );
                if unusable_output {
                    self.output_error = Some(error.to_string());
                }
                return Err(if over_input_limit(error) {
                    RequestError::ContextLimit(message)
                } else if rate_limited {
                    RequestError::RateLimited {
                        message,
                        after: retry_delay(error),
                        scope: BusyScope::Account,
                    }
                } else if transient || unusable_output {
                    retryable(message)
                } else {
                    terminal(message)
                });
            }
            _ => {
                return Err(terminal(format!(
                    "unsupported stream event {}",
                    event["event_type"]
                )));
            }
        }
        Ok(None)
    }
}
