use std::{
    collections::{HashMap, HashSet},
    future::Future,
    hash::{DefaultHasher, Hash, Hasher},
    io::Cursor,
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    },
    time::Instant,
};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use image::{ImageFormat, ImageReader, codecs::jpeg::JpegEncoder, imageops::FilterType};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tracing::warn;

use crate::{
    backoff::BusyScope,
    context::RUNNING_PLACEHOLDER,
    dialect::Dialect,
    item::{
        Content, FunctionCall, FunctionCallOutput, FunctionCallTag, Item, Message, MessageTag,
        Reasoning, ReasoningSource, ReasoningTag, Role,
    },
    responses::{
        Authorizer, Completion, Endpoint, EventSink, ModelEntry, PREVIEW_OUTPUT_TOKENS,
        PREVIEW_STREAM_BYTES, Request, RequestError, ResponsesClient, RetryPolicy, Routing,
        SentResponse, SessionAuth, SharedBackoff, SseFrames, StreamDiagnostics, StreamEvent,
        StreamPhase, Usage, format_http_error, http_client_awaiting_headers, parse_frame,
        quota_error, read_http_error, retry_after, with_retries_with,
    },
};

pub const ANTHROPIC_VERSION: &str = "2023-06-01";
const ANTHROPIC_BETA: &str = "thinking-binding-controls-2026-08-01";

/// Separates two model responses that had no input between them. The API
/// joins consecutive assistant messages, and the latest one must be exactly
/// the last response. `body` sends the same text to re-call the model, so a
/// later request repeats the prefix the response's thinking was bound to.
pub const NO_INPUT_TURN: &str = "Continue from the conversation above. Inspect any tool results that arrived during your last reply. If no further work or response is needed, end your turn.";

fn cache_breakpoint() -> Value {
    // One hour, not the default five minutes: long tool calls and peer waits separate an agent's model calls.
    json!({"type": "ephemeral", "ttl": "1h"})
}

/// A block standing in for a tool result that has not arrived. It is replaced
/// by the result on a later call, so a cache breakpoint on it could never be
/// matched again.
fn is_placeholder(block: &Value) -> bool {
    block["type"] == "tool_result" && block["content"] == RUNNING_PLACEHOLDER
}

/// Marks the settled end of each of the last two user messages: the block
/// before that message's first running-tool placeholder, or its last block
/// when it holds none. A message that opens with a placeholder is skipped.
/// Everything up to a marked block is settled history, so the next request
/// repeats it byte for byte and the entry written here is read back.
fn mark_breakpoints(messages: &mut [Value]) {
    let mut marked = 0;
    for message in messages.iter_mut().rev() {
        if marked == 2 {
            break;
        }
        if message["role"] != "user" {
            continue;
        }
        let Some(blocks) = message["content"].as_array_mut() else {
            continue;
        };
        let settled = blocks
            .iter()
            .position(is_placeholder)
            .unwrap_or(blocks.len());
        if let Some(block) = blocks[..settled].last_mut() {
            block["cache_control"] = cache_breakpoint();
            marked += 1;
        }
    }
}

fn data_url_parts(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?;
    Some((mime.to_owned(), data.to_owned()))
}

/// The Messages API block for one part of a message. Text that is empty or
/// only whitespace has none: the API refuses such a block with a 400, and a
/// model's own reply can be one (a newline before a tool call), which every
/// later request of the thread would replay.
fn content_block(part: &Content) -> Option<Value> {
    match part {
        Content::InputText { text, .. } | Content::OutputText { text, .. } => {
            (!text.trim().is_empty()).then(|| json!({"type":"text","text":text}))
        }
        Content::InputImage { image_url } => {
            let (mime, data) = data_url_parts(image_url)?;
            Some(json!({"type":"image","source":{"type":"base64","media_type":mime,"data":data}}))
        }
        Content::Other => None,
    }
}

fn thinking_block(reasoning: &Reasoning) -> Option<Value> {
    if reasoning.source() != ReasoningSource::Anthropic {
        return None;
    }
    let signature = reasoning.encrypted_content.as_deref()?;
    if let Some(data) = signature.strip_prefix("redacted:") {
        return Some(json!({"type":"redacted_thinking","data":data}));
    }
    let text = reasoning
        .summary
        .iter()
        .filter_map(|s| s["text"].as_str())
        .collect::<Vec<_>>()
        .join("");
    Some(json!({"type":"thinking","thinking":text,"signature":signature}))
}

pub fn messages(items: &[Item]) -> Vec<Value> {
    let items = &replayable(items);
    let calls: HashMap<&str, &FunctionCall> = items
        .iter()
        .filter_map(|item| match item {
            Item::FunctionCall(call) => Some((call.call_id.as_str(), call)),
            _ => None,
        })
        .collect();
    let mut messages: Vec<(String, Vec<Value>)> = Vec::new();
    let push = |role: &str, block: Value, messages: &mut Vec<(String, Vec<Value>)>| match messages
        .last_mut()
    {
        Some((last_role, blocks)) if last_role == role => {
            if block["type"] == "tool_result" {
                let end = blocks.partition_point(|block| block["type"] == "tool_result");
                blocks.insert(end, block);
            } else {
                blocks.push(block);
            }
        }
        _ => messages.push((role.to_owned(), vec![block])),
    };
    let mut open_tool_uses: Vec<String> = Vec::new();
    let mut response: Option<&str> = None;
    let mut index = 0;
    while index < items.len() {
        let item = &items[index];
        if let Some(next) = response_id(item) {
            let continues = messages.last().is_some_and(|(role, _)| role == "assistant");
            // A response after `pause_turn` continues the same assistant turn.
            let resumes = index > 0 && is_pause(&items[index - 1]);
            if continues && !resumes && response.is_some_and(|current| current != next) {
                if open_tool_uses.is_empty() {
                    push(
                        "user",
                        json!({"type":"text","text":NO_INPUT_TURN}),
                        &mut messages,
                    );
                }
                for call_id in open_tool_uses.drain(..) {
                    push(
                        "user",
                        json!({"type":"tool_result","tool_use_id":call_id,"content":RUNNING_PLACEHOLDER,"is_error":false}),
                        &mut messages,
                    );
                }
            }
            response = Some(next);
        }
        let assistant_side = matches!(
            item,
            Item::Reasoning(_)
                | Item::FunctionCall(_)
                | Item::Message(Message {
                    role: Role::Assistant,
                    ..
                })
        ) || matches!(item, Item::Other(other) if crate::hosted_search::belongs_to(other, "anthropic") && crate::hosted_search::is_hosted(other));
        if !assistant_side && !open_tool_uses.is_empty() {
            let mut answered: HashSet<&str> = HashSet::new();
            let mut cursor = index;
            while let Some(Item::FunctionCallOutput(output)) = items.get(cursor) {
                if output.output != RUNNING_PLACEHOLDER {
                    if open_tool_uses.contains(&output.call_id) {
                        push(
                            "user",
                            json!({"type":"tool_result","tool_use_id":output.call_id,"content":output.output,"is_error":output.is_error}),
                            &mut messages,
                        );
                        answered.insert(output.call_id.as_str());
                    } else {
                        push("user", late_result(&calls, output), &mut messages);
                    }
                }
                cursor += 1;
            }
            for call_id in open_tool_uses.drain(..) {
                if !answered.contains(call_id.as_str()) {
                    push(
                        "user",
                        json!({"type":"tool_result","tool_use_id":call_id,"content":RUNNING_PLACEHOLDER,"is_error":false}),
                        &mut messages,
                    );
                }
            }
            if cursor > index {
                index = cursor;
                continue;
            }
        }
        match item {
            Item::Message(message) => {
                let role = if message.role == Role::Assistant {
                    "assistant"
                } else {
                    "user"
                };
                for part in &message.content {
                    if let Some(block) = content_block(part) {
                        push(role, block, &mut messages);
                    }
                }
            }
            Item::Reasoning(reasoning) => {
                if let Some(block) = thinking_block(reasoning) {
                    push("assistant", block, &mut messages);
                }
            }
            Item::FunctionCall(call) => {
                let input: Value =
                    serde_json::from_str(&call.arguments).unwrap_or_else(|_| json!({}));
                push(
                    "assistant",
                    json!({"type":"tool_use","id":call.call_id,"name":call.name,"input":input}),
                    &mut messages,
                );
                open_tool_uses.push(call.call_id.clone());
            }
            Item::FunctionCallOutput(output) => {
                if output.output != RUNNING_PLACEHOLDER {
                    push("user", late_result(&calls, output), &mut messages);
                }
            }
            Item::Other(other) => {
                if other["type"] == crate::hosted_search::ANTHROPIC_BLOCK {
                    push("assistant", other["block"].clone(), &mut messages);
                }
            }
        }
        index += 1;
    }
    for call_id in open_tool_uses {
        push(
            "user",
            json!({"type":"tool_result","tool_use_id":call_id,"content":RUNNING_PLACEHOLDER,"is_error":false}),
            &mut messages,
        );
    }
    if messages
        .first()
        .is_some_and(|(role, _)| role == "assistant")
    {
        messages.insert(
            0,
            (
                "user".to_owned(),
                vec![json!({"type":"text","text":"(conversation resumes)"})],
            ),
        );
    }
    messages
        .into_iter()
        .map(|(role, content)| json!({"role":role,"content":content}))
        .collect()
}

/// The Messages API response an item came from: its client names reasoning
/// and assistant text `{message}:{block}`. Calls carry no such id and belong
/// to the response before them.
fn response_id(item: &Item) -> Option<&str> {
    let id = match item {
        Item::Other(other)
            if crate::hosted_search::is_hosted(other)
                && crate::hosted_search::belongs_to(other, "anthropic") =>
        {
            other["id"].as_str()?
        }
        Item::Reasoning(reasoning) if reasoning.source() == ReasoningSource::Anthropic => {
            reasoning.id.as_str()
        }
        Item::Message(Message {
            role: Role::Assistant,
            id: Some(id),
            ..
        }) => id.as_str(),
        _ => return None,
    };
    id.split_once(':').map(|(message, _)| message)
}

/// `items` as Claude can replay them.
///
/// A paused response continues in the next response, which returns the
/// results of the paused server calls; Claude needs the paused response and
/// its continuations as one assistant message. Messages and tool results
/// recorded while such a turn ran (a steer, a late result) move ahead of it,
/// in order. Server calls that never got a result (Stop, a failed retry,
/// the pause limit) cannot be replayed and are left out, except in a paused
/// turn at the very end, which this request resumes.
fn replayable(items: &[Item]) -> Vec<Item> {
    let block = |item: &Item| match item {
        Item::Other(other) if other["type"] == crate::hosted_search::ANTHROPIC_BLOCK => {
            Some(other["block"].clone())
        }
        _ => None,
    };
    // Response ids in order, with their item positions.
    let mut responses: Vec<(&str, Vec<usize>)> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        if !is_response_part(item) {
            continue;
        }
        let Some(id) = response_id(item) else {
            continue;
        };
        match responses.iter_mut().find(|(response, _)| *response == id) {
            Some((_, positions)) => positions.push(index),
            None => responses.push((id, vec![index])),
        }
    }
    // Paused responses joined to the continuations that answer their calls:
    // each chain lists its responses' item positions.
    let mut chains: Vec<Vec<&Vec<usize>>> = Vec::new();
    let mut unfinished: HashSet<String> = HashSet::new();
    let mut last_paused = false;
    for positions in responses.iter().map(|(_, positions)| positions) {
        let parts: Vec<Value> = positions.iter().filter_map(|&p| block(&items[p])).collect();
        let continues = last_paused
            && parts.iter().any(|part| {
                part["tool_use_id"]
                    .as_str()
                    .is_some_and(|call| unfinished.contains(call))
            });
        if !continues {
            chains.push(Vec::new());
            unfinished.clear();
        }
        chains.last_mut().unwrap().push(positions);
        for part in &parts {
            if part["type"] == "server_tool_use"
                && let Some(call) = part["id"].as_str()
            {
                unfinished.insert(call.to_owned());
            }
            if let Some(call) = part["tool_use_id"].as_str() {
                unfinished.remove(call);
            }
        }
        last_paused = positions.iter().any(|&p| is_pause(&items[p]));
    }
    // Sort key: input recorded inside a paused turn (between its first and
    // last response part) sorts just before the turn. Function calls stay
    // with the response they follow.
    let mut key: Vec<(usize, u8, usize)> = (0..items.len()).map(|i| (i, 1, i)).collect();
    for chain in chains.iter().filter(|chain| chain.len() > 1) {
        let start = chain[0][0];
        let end = *chain.last().unwrap().last().unwrap();
        let members: HashSet<usize> = chain
            .iter()
            .flat_map(|parts| parts.iter().copied())
            .collect();
        for (index, slot) in key.iter_mut().enumerate().take(end + 1).skip(start) {
            if !members.contains(&index) && !matches!(items[index], Item::FunctionCall(_)) {
                *slot = (start, 0, index);
            }
        }
    }
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&index| key[index]);
    let mut replay: Vec<Item> = order.iter().map(|&index| items[index].clone()).collect();
    // A paused turn at the end resumes as it is.
    let resumable = if items.last().is_some_and(is_pause) {
        let first = chains
            .last()
            .and_then(|chain| chain.first())
            .and_then(|parts| parts.first())
            .copied();
        first.map_or(replay.len(), |first| {
            order.iter().position(|&index| index == first).unwrap()
        })
    } else {
        replay.len()
    };
    let tail = replay.split_off(resumable);
    drop_unfinished_server_calls(&mut replay);
    replay.extend(tail);
    replay
}

/// Part of a model response: assistant text, reasoning, or a hosted record.
fn is_response_part(item: &Item) -> bool {
    match item {
        Item::Message(message) => message.role == Role::Assistant,
        Item::Reasoning(_) => true,
        Item::Other(other) => crate::hosted_search::is_hosted(other),
        _ => false,
    }
}

fn is_pause(item: &Item) -> bool {
    matches!(item, Item::Other(other) if other["type"] == crate::hosted_search::ANTHROPIC_PAUSE)
}

/// A result that arrived after its batch's user turn was already sent. Its
/// `tool_result` slot holds a placeholder, so it travels as text.
fn late_result(calls: &HashMap<&str, &FunctionCall>, output: &FunctionCallOutput) -> Value {
    let call = calls.get(output.call_id.as_str()).copied();
    json!({"type":"text","text":output.late_text(call)})
}

pub fn tools(tools: &[Value]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool["name"],
                "description": tool["description"],
                "input_schema": tool["parameters"],
            })
        })
        .collect()
}

/// Thinking is adaptive (the model decides how much to think, effort steers
/// it) and summarized so the thinking text streams back for the trace. A
/// thinking block whose prefix or system prompt changed since it was signed,
/// as after compaction or a workspace switch, is dropped rather than rejected.
pub fn body(request: &Request) -> Result<Value> {
    body_at(request, "")
}

/// `body` for the endpoint at `base_url`, which picks the web search tool
/// version. Server tool blocks are sent back only while web search is
/// offered; without the tool the API rejects them. Blocks from another
/// model or endpoint go as text (`as_text`), and so do all of them while the
/// request searches with River Pilot's own tool instead.
pub fn body_at(request: &Request, base_url: &str) -> Result<Value> {
    body_and_left_out(request, base_url).map(|(body, _)| body)
}

/// `body_at`, and the images it carries as notes (`images::image_key`).
fn body_and_left_out(request: &Request, base_url: &str) -> Result<(Value, Vec<u64>)> {
    let mut left_out = Vec::new();
    let origin = Origin {
        model: request.model.clone(),
        base_url: base_url.to_owned(),
    };
    let sendable = |item: &Item| match item {
        Item::Other(other) if crate::hosted_search::is_hosted(other) => {
            request.web_search.is_some()
                && (!crate::hosted_search::belongs_to(other, "anthropic") || origin.produced(other))
        }
        _ => true,
    };
    let searches =
        request.web_search.is_some() || crate::hosted_search::lists_replaced(&request.tools);
    let rewritten;
    let input = if request.input.iter().all(sendable) {
        request.input.as_slice()
    } else {
        rewritten = request
            .input
            .iter()
            .filter_map(|item| match item {
                _ if sendable(item) => Some(item.clone()),
                Item::Other(other) if searches => as_text(other),
                _ => None,
            })
            .collect::<Vec<_>>();
        rewritten.as_slice()
    };
    let mut messages = messages(input);
    for (message_index, message) in messages.iter_mut().enumerate() {
        for (block_index, block) in message["content"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            if block["type"] == "image"
                && let Err(error) = resize_image_source(&mut block["source"])
            {
                if let Some(data) = block["source"]["data"].as_str() {
                    left_out.push(crate::images::key(data));
                }
                warn!(
                    message = message_index,
                    block = block_index,
                    error = format!("{error:#}"),
                    "an image in the request cannot be sent; replacing it with a note"
                );
                *block = json!({"type":"text","text":format!("[An image was here, but it could not be sent: {error:#}]")});
            }
        }
    }
    // A paused response is resumed by sending it back as the last message.
    if messages
        .last()
        .is_some_and(|message| message["role"] == "assistant")
        && !input.last().is_some_and(is_pause)
    {
        messages.push(json!({
            "role": "user",
            "content": [{"type": "text", "text": NO_INPUT_TURN}],
        }));
    }
    let mut system = json!(request.instructions);
    if request.thread.is_some() {
        if !request.instructions.is_empty() {
            system = json!([{"type": "text", "text": request.instructions, "cache_control": cache_breakpoint()}]);
        }
        mark_breakpoints(&mut messages);
    }
    let tools = match &request.web_search {
        Some(search) => {
            let mut tools = tools(&crate::hosted_search::without_replaced(&request.tools));
            tools.push(search.anthropic_tool(&request.model, base_url));
            tools
        }
        None => tools(&request.tools),
    };
    let mut body = json!({
        "model": request.model,
        "max_tokens": max_tokens(&request.model),
        "system": system,
        "messages": messages,
        "tools": tools,
        "stream": true,
        "thinking": {
            "type": "adaptive",
            "display": "summarized",
            "block_binding": {"prefix_mismatch_behavior": "drop_block"},
        },
    });
    if let Some(effort) = request
        .effort
        .as_deref()
        .filter(|effort| !effort.is_empty())
    {
        body["output_config"] = json!({"effort": effort});
    }
    if request.tools_read_only
        && body["tools"]
            .as_array()
            .is_some_and(|tools| !tools.is_empty())
    {
        body["tool_choice"] = json!({"type": "none"});
    }
    Ok((body, left_out))
}

pub(crate) const IMAGE_MAX_DIMENSION: u32 = 2_000;
pub(crate) const IMAGE_MAX_BYTES: usize = 5_000_000;

pub(crate) fn resize_image_base64(data: &str) -> Result<(&'static str, Option<String>)> {
    let bytes = STANDARD.decode(data).context("decoding image base64")?;
    let (media_type, resized) = resize_image_bytes(&bytes)?;
    Ok((media_type, resized.map(|bytes| STANDARD.encode(bytes))))
}

/// `bytes` decoded in full, and sent as they are when they are a PNG, JPEG,
/// GIF or WebP within the limits that every server takes. Otherwise they are
/// encoded again: as a PNG when only the format (BMP or TIFF, which neither
/// Anthropic nor OpenAI takes) or the shape changes, else as below. The
/// media type comes from the bytes themselves: a file name or header can say
/// JPEG over PNG data. An image that does not decode is an error: servers
/// refuse the whole request over it. A server that decodes with this crate
/// and its default allocation limit decodes what decodes here.
pub(crate) fn resize_image_bytes(bytes: &[u8]) -> Result<(&'static str, Option<Vec<u8>>)> {
    /// A resized image with nothing see-through is re-encoded as a JPEG at
    /// this quality, where a PNG of a photograph was several times its file's
    /// size. Confirmed by the maintainer, 2026-11-30.
    const JPEG_QUALITY: u8 = 85;
    /// Hugging Face's `smart_resize`, which vision models' servers run,
    /// refuses an image one side of which is more than this many times the
    /// other. Such an image is padded with white to this shape rather than
    /// left out, and scaling keeps the shape.
    const MAX_ASPECT_RATIO: u32 = 200;
    use image::{ImageDecoder as _, metadata::Orientation};

    let format = image::guess_format(bytes).context("reading the image format from its bytes")?;
    let kept = match format {
        ImageFormat::Png => Some("image/png"),
        ImageFormat::Jpeg => Some("image/jpeg"),
        ImageFormat::Gif => Some("image/gif"),
        ImageFormat::WebP => Some("image/webp"),
        ImageFormat::Bmp | ImageFormat::Tiff => None,
        other => bail!("unsupported image format {other:?}"),
    };
    let reader = || ImageReader::new(Cursor::new(bytes)).with_guessed_format();
    // Keep `ImageReader::decode` so `image`'s default decoded-allocation limit
    // still bounds decompressed pixel buffers before decoding.
    let mut image = reader()?.decode().context("decoding the image")?;
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        bail!("the image has no pixels");
    }
    let sliver = width.max(height) > MAX_ASPECT_RATIO * width.min(height);
    let within = width <= IMAGE_MAX_DIMENSION
        && height <= IMAGE_MAX_DIMENSION
        && bytes.len() <= IMAGE_MAX_BYTES;
    if within
        && !sliver
        && let Some(media_type) = kept
    {
        return Ok((media_type, None));
    }
    let orientation = reader()?
        .into_decoder()
        .and_then(|mut decoder| decoder.orientation())
        .unwrap_or(Orientation::NoTransforms);
    image.apply_orientation(orientation);
    // A float TIFF: PNG and JPEG take 8 bits a channel.
    match image {
        image::DynamicImage::ImageRgb32F(_) => image = image.to_rgb8().into(),
        image::DynamicImage::ImageRgba32F(_) => image = image.to_rgba8().into(),
        _ => {}
    }
    // A picture with nothing see-through goes as JPEG. PNG keeps every pixel,
    // which makes a photograph several times the size of the JPEG it came from.
    let opaque =
        !image.color().has_alpha() || image.to_rgba8().pixels().all(|pixel| pixel.0[3] == u8::MAX);
    let mut png = within || !opaque;
    // `resize` scales to the largest size within its bounds, so an image over
    // the byte limit alone keeps its own size.
    let mut resized = if image.width() > IMAGE_MAX_DIMENSION || image.height() > IMAGE_MAX_DIMENSION
    {
        image.resize(
            IMAGE_MAX_DIMENSION,
            IMAGE_MAX_DIMENSION,
            FilterType::Triangle,
        )
    } else {
        image
    };
    // Padded after scaling, so the canvas is never larger than what is sent.
    let (long, short) = (
        resized.width().max(resized.height()),
        resized.width().min(resized.height()),
    );
    if long > MAX_ASPECT_RATIO * short {
        let thickness = long.div_ceil(MAX_ASPECT_RATIO);
        let mut padded = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            resized.width().max(thickness),
            resized.height().max(thickness),
            image::Rgba([u8::MAX; 4]),
        ));
        image::imageops::overlay(&mut padded, &resized, 0, 0);
        resized = padded;
    }
    loop {
        let mut encoded = Cursor::new(Vec::new());
        let media_type = if png {
            resized
                .write_to(&mut encoded, ImageFormat::Png)
                .context("encoding resized image as PNG")?;
            "image/png"
        } else {
            JpegEncoder::new_with_quality(&mut encoded, JPEG_QUALITY)
                .encode_image(&resized.to_rgb8())
                .context("encoding resized image as JPEG")?;
            "image/jpeg"
        };
        if encoded.get_ref().len() <= IMAGE_MAX_BYTES {
            return Ok((media_type, Some(encoded.into_inner())));
        }
        if png && opaque {
            png = false;
            continue;
        }
        resized = resized.resize(
            (resized.width() / 2).max(1),
            (resized.height() / 2).max(1),
            FilterType::Triangle,
        );
    }
}

fn resize_image_source(source: &mut Value) -> Result<()> {
    let data = source["data"]
        .as_str()
        .context("image source has no base64 data")?;
    let (media_type, resized) = crate::images::checked(data)?;
    match resized {
        Some(data) => *source = json!({"type":"base64","media_type":media_type,"data":&*data}),
        None => source["media_type"] = json!(media_type),
    }
    Ok(())
}

/// What takes an image's place in a request sent again without its images.
pub(crate) const IMAGE_LEFT_OUT: &str = "[An image was here. It was left out because this request could not be sent in time with its images. If the text names the image's file, open that file to see the image.]";

/// The start of a history whose images a request could not carry: its first
/// `through` input items, which `fingerprint` stands for.
#[derive(Clone, Copy)]
pub(crate) struct LeftOut {
    pub(crate) through: usize,
    pub(crate) fingerprint: u64,
}

/// Stands for the items of `items`, in order: each message's role, ID, text
/// and images, and each tool call's ID. A history that was rewritten
/// (compacted, forked, a message replaced) has another fingerprint, so images
/// that moved into its start are not taken for the ones that were left out. A
/// tool result is its call's ID alone: a result that arrives in place of its
/// placeholder changes nothing.
pub(crate) fn fingerprint(items: &[Item]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for item in items {
        match item {
            Item::Message(message) => {
                (0_u8, message.role as u8, &message.id, message.content.len()).hash(&mut hasher);
                for part in &message.content {
                    match part {
                        Content::InputText { text, .. } => (0_u8, text.as_str()),
                        Content::InputImage { image_url } => (1_u8, image_url.as_str()),
                        Content::OutputText { text, .. } => (2_u8, text.as_str()),
                        Content::Other => (3_u8, ""),
                    }
                    .hash(&mut hasher);
                }
            }
            Item::Reasoning(_) => 1_u8.hash(&mut hasher),
            Item::FunctionCall(call) => (2_u8, &call.call_id).hash(&mut hasher),
            Item::FunctionCallOutput(output) => (3_u8, &output.call_id).hash(&mut hasher),
            Item::Other(_) => 4_u8.hash(&mut hasher),
        }
    }
    hasher.finish()
}

/// `request` with each image in its first `through` input items replaced by
/// `IMAGE_LEFT_OUT`. Later items keep their images.
fn without_images(request: &Request, through: usize) -> Request {
    let input = request
        .input
        .iter()
        .enumerate()
        .map(|(index, item)| match item {
            Item::Message(message)
                if index < through
                    && message
                        .content
                        .iter()
                        .any(|part| matches!(part, Content::InputImage { .. })) =>
            {
                Item::Message(Message {
                    kind: message.kind,
                    role: message.role,
                    content: message
                        .content
                        .iter()
                        .map(|part| match part {
                            Content::InputImage { .. } => Content::input_text(IMAGE_LEFT_OUT),
                            other => other.clone(),
                        })
                        .collect(),
                    phase: message.phase.clone(),
                    native_step: None,
                    id: message.id.clone(),
                })
            }
            other => other.clone(),
        })
        .collect();
    Request {
        model: request.model.clone(),
        instructions: request.instructions.clone(),
        input,
        tools: request.tools.clone(),
        effort: request.effort.clone(),
        thread: request.thread.clone(),
        tools_read_only: request.tools_read_only,
        force_tools_none: request.force_tools_none,
        web_search: request.web_search.clone(),
    }
}

/// A request body with images on its way out, sent in pieces so that a
/// failure can tell an upload that had not finished from an endpoint that
/// was slow to answer.
pub(crate) struct Upload {
    pub(crate) size: usize,
    pub(crate) images: usize,
    /// How much of the body the connection has taken so far.
    pub(crate) handed_over: Arc<AtomicUsize>,
}

impl Upload {
    const PIECE: usize = 1 << 16;

    /// `bytes` as a body that counts each piece the connection takes. A body
    /// made again, as after a refreshed sign-in, counts from nothing.
    pub(crate) fn body(&self, bytes: Arc<[u8]>) -> reqwest::Body {
        self.handed_over.store(0, Ordering::Relaxed);
        let handed_over = self.handed_over.clone();
        let pieces = (0..bytes.len()).step_by(Self::PIECE).map(move |start| {
            let end = (start + Self::PIECE).min(bytes.len());
            handed_over.store(end, Ordering::Relaxed);
            Ok::<_, std::convert::Infallible>(bytes[start..end].to_vec())
        });
        reqwest::Body::wrap_stream(futures_util::stream::iter(pieces))
    }

    pub(crate) fn unfinished(&self) -> bool {
        self.handed_over.load(Ordering::Relaxed) < self.size
    }
}

impl std::fmt::Display for Upload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let megabytes = |bytes: usize| bytes as f64 / 1e6;
        write!(f, "a {:.1} MB request with ", megabytes(self.size))?;
        match self.images {
            1 => write!(f, "1 image")?,
            count => write!(f, "{count} images")?,
        }
        match self.handed_over.load(Ordering::Relaxed) {
            sent if sent < self.size => write!(f, ", {:.1} MB of it sent", megabytes(sent)),
            _ => write!(f, ", all of it sent"),
        }
    }
}

fn image_blocks(body: &Value) -> usize {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|block| block["type"] == "image")
        .count()
}

pub struct MessagesClient {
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

impl MessagesClient {
    pub fn new(endpoint: Endpoint, retry: RetryPolicy) -> Result<Self> {
        Ok(Self {
            authorizer: Authorizer::new(endpoint)?,
            dialect: Dialect::default(),
            http: http_client_awaiting_headers()?,
            retry,
            headers: reqwest::header::HeaderMap::from_iter([(
                reqwest::header::HeaderName::from_static("anthropic-beta"),
                reqwest::header::HeaderValue::from_static(ANTHROPIC_BETA),
            )]),
            left_out: Mutex::new(None),
            backoff: None,
            provider_name: None,
        })
    }

    pub fn with_header(mut self, header: Option<&str>) -> Result<Self> {
        if let Some(header) = header {
            let (name, mut value) = crate::responses::request_header(header)?;
            if name == "anthropic-beta" {
                value = reqwest::header::HeaderValue::from_str(&format!(
                    "{ANTHROPIC_BETA},{}",
                    value.to_str()?
                ))?;
            }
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

    /// The provider's dialect; its `betas` join the `anthropic-beta` header.
    pub fn with_dialect(mut self, dialect: Dialect) -> Result<Self> {
        if !dialect.betas.is_empty() {
            let current = self
                .headers
                .get("anthropic-beta")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            let mut flags: Vec<&str> = current
                .split(',')
                .map(str::trim)
                .filter(|flag| !flag.is_empty())
                .collect();
            for beta in &dialect.betas {
                if !flags.contains(&beta.as_str()) {
                    flags.push(beta);
                }
            }
            self.headers.insert(
                reqwest::header::HeaderName::from_static("anthropic-beta"),
                reqwest::header::HeaderValue::from_str(&flags.join(","))
                    .context("invalid anthropic-beta flag")?,
            );
        }
        self.dialect = dialect;
        Ok(self)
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

    /// Sends `body`. A body with images goes out in pieces (`Upload`).
    /// `stalled` is set when part of such a body was still unsent as the idle
    /// timeout passed or as the endpoint answered 408: the request is too
    /// large to send in time. A reply that is slow after the whole request
    /// arrived, and a connection that breaks, say nothing about its size.
    async fn send(
        &self,
        body: &Value,
        stalled: &AtomicBool,
        one_shot: bool,
        resends: Option<&AtomicU32>,
    ) -> Result<SentResponse, RequestError> {
        let url = self.endpoint().url("messages");
        let upload = match image_blocks(body) {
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
                .header("anthropic-version", ANTHROPIC_VERSION)
                .headers(self.headers.clone());
            match &upload {
                // Sent again after a refreshed sign-in, the body
                // starts over, and so does its count of what went out.
                Some((upload, bytes)) => request
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .header(reqwest::header::CONTENT_LENGTH, upload.size)
                    .body(upload.body(Arc::clone(bytes))),
                None => request.json(body),
            }
        };
        // A one-shot request (a next-message preview, which carries no
        // images) is sent once: a rejected sign-in is not refreshed for it.
        let send = async {
            if one_shot {
                self.authorizer.send_once("messages", build).await
            } else {
                self.authorizer
                    .send_described(
                        build,
                        |error| match &upload {
                            Some((upload, _)) if error.is_timeout() && !error.is_connect() => {
                                stalled.store(upload.unfinished(), Ordering::Relaxed);
                                format!(
                                    "request to messages failed: no reply began within {}s of sending {upload}",
                                    started.elapsed().as_secs()
                                )
                            }
                            _ => format!("request to messages failed: {error}"),
                        },
                        resends,
                    )
                    .await
            }
        };
        let sent = tokio::time::timeout(self.retry.first_event_timeout, send)
            .await
            .map_err(|_| {
                let message = match &upload {
                    Some((upload, _)) => {
                        stalled.store(upload.unfinished(), Ordering::Relaxed);
                        format!(
                            "request to messages failed: no reply began within {:?} of sending {upload}",
                            self.retry.first_event_timeout
                        )
                    }
                    None => format!(
                        "request to messages timed out waiting {:?} for response headers; provider acceptance is unknown",
                        self.retry.first_event_timeout
                    ),
                };
                retryable(message)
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
        let mut upload_stalled = false;
        let late = match &upload {
            Some((upload, _)) if status == reqwest::StatusCode::REQUEST_TIMEOUT => {
                upload_stalled = upload.unfinished();
                stalled.store(upload_stalled, Ordering::Relaxed);
                format!(" (sending {upload})")
            }
            _ => String::new(),
        };
        let quota = self.dialect.quota_exhausted(response.headers());
        let after = retry_after(response.headers());
        let repeatable = self.dialect.repeatable(response.headers());
        let error_body = read_http_error(response, self.retry.idle_timeout).await;
        let message = format_http_error(
            "messages",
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
        if quota || quota_error(&text) || matches!(status.as_u16(), 401 | 403) {
            return Err(RequestError::Terminal(message));
        }
        if status == reqwest::StatusCode::BAD_REQUEST
            && serde_json::from_str::<Value>(&text)
                .ok()
                .is_some_and(|body| {
                    body["type"] == "error"
                        && body["error"]["type"] == "invalid_request_error"
                        && body["error"]["message"]
                            .as_str()
                            .is_some_and(|message| message.starts_with("prompt is too long:"))
                })
        {
            return Err(RequestError::ContextLimit(message));
        }
        Err(
            RequestError::from_status(status, &text, message, after, &self.endpoint().base_url)
                .unavailable(status, &self.endpoint().base_url, repeatable),
        )
    }

    /// The models `GET <base>/models` lists, with their owners where the
    /// server names them.
    pub async fn models(&self) -> Result<Vec<ModelEntry>> {
        let url = self.endpoint().url("models?limit=1000");
        let betas = self.dialect.betas.join(",");
        crate::auth::list_models(&self.authorizer, &url, || {
            let request = self
                .http
                .get(&url)
                .header("anthropic-version", ANTHROPIC_VERSION);
            if betas.is_empty() {
                request
            } else {
                request.header("anthropic-beta", &betas)
            }
        })
        .await
    }

    /// One stateless, tool-less, text-only Messages request without retries or thinking.
    pub async fn preview_text(
        &self,
        model: &str,
        instructions: &str,
        input: String,
    ) -> Result<Option<String>> {
        let body = json!({
            "model": model,
            "max_tokens": PREVIEW_OUTPUT_TOKENS,
            "system": instructions,
            "messages": [{"role": "user", "content": [{"type": "text", "text": input}]}],
            "tools": [],
            "stream": true,
        });
        let (sink, events) = tokio::sync::mpsc::channel(1);
        drop(events);
        let stalled = AtomicBool::new(false);
        let done = self
            .stream_once(&body, &sink, &stalled, Some(PREVIEW_STREAM_BYTES), None)
            .await?;
        Ok(done.preview_text())
    }

    async fn stream_once(
        &self,
        body: &Value,
        sink: &EventSink,
        stalled: &AtomicBool,
        mut byte_budget: Option<usize>,
        resends: Option<&AtomicU32>,
    ) -> Result<Completion, RequestError> {
        let SentResponse { response, sent_at } = self
            .send(body, stalled, byte_budget.is_some(), resends)
            .await?;
        let auth_resends = resends.map_or(0, |counter| counter.swap(0, Ordering::Relaxed));
        let routing = Routing::observe(self.endpoint(), body, response.headers())
            .with_attempt(sent_at, auth_resends);
        let _ = sink.send(StreamEvent::Answered(routing)).await;
        let mut diagnostics = StreamDiagnostics::new("messages", self.endpoint(), body, &response);
        let mut stream = response.bytes_stream();
        let mut frames = SseFrames::default();
        let mut state = Blocks {
            origin: Origin {
                model: body["model"].as_str().unwrap_or_default().to_owned(),
                base_url: self.endpoint().base_url.clone(),
            },
            ..Blocks::default()
        };
        let mut phase = StreamPhase::FirstEvent;
        let mut last_event_at = tokio::time::Instant::now();
        let mut deadline = last_event_at + self.retry.stream_timeout(phase);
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
            frames.push_bounded(&chunk, &mut byte_budget)?;
            while let Some(frame) = frames.next_frame()? {
                let event = parse_frame(&frame)?;
                // Between content events, the server's keepalives say the model
                // is still at work, as before a long tool call's first delta.
                let keepalive = match &event {
                    Some(event) => event["type"] == "ping",
                    None => {
                        self.dialect.progress_keepalives
                            && frame.lines().any(|line| line.starts_with(':'))
                    }
                };
                if keepalive && phase == StreamPhase::Idle {
                    deadline = self.retry.keepalive_deadline(deadline, last_event_at);
                }
                let Some(event) = event else {
                    continue;
                };
                let _ = sink.send(StreamEvent::Raw(event.clone())).await;
                if let Some(refused) =
                    crate::responses::streamed_usage_refusal(&self.dialect, &event)
                {
                    let _ = sink.send(StreamEvent::Failed(refused.to_string())).await;
                    return Err(refused);
                }
                let event_type = event["type"].as_str().unwrap_or("");
                match event_type {
                    "message_start" => {
                        state.message_id =
                            event["message"]["id"].as_str().unwrap_or("msg").to_owned();
                        let usage = &event["message"]["usage"];
                        state.usage.input_tokens = usage["input_tokens"].as_u64().unwrap_or(0)
                            + usage["cache_creation_input_tokens"].as_u64().unwrap_or(0)
                            + usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
                        state.usage.cached_input_tokens =
                            usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
                        state.usage.cache_creation_input_tokens =
                            usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                    }
                    "content_block_start" => {
                        let index = event["index"].as_u64().unwrap_or(0);
                        let block = &event["content_block"];
                        let kind = block["type"].as_str().unwrap_or("").to_owned();
                        let open = OpenBlock {
                            kind: kind.clone(),
                            id: block["id"].as_str().unwrap_or("").to_owned(),
                            name: block["name"].as_str().unwrap_or("").to_owned(),
                            text: block["text"].as_str().unwrap_or("").to_owned(),
                            json: String::new(),
                            signature: block["signature"].as_str().unwrap_or("").to_owned(),
                            data: block["data"].as_str().unwrap_or("").to_owned(),
                            citations: Vec::new(),
                            raw: block.clone(),
                        };
                        if kind != "text"
                            && let Some(item) = state.end_text_run()
                        {
                            let _ = sink.send(StreamEvent::ItemDone(item)).await;
                        }
                        if !KNOWN_BLOCKS.contains(&kind.as_str()) {
                            let item = server_item(
                                format!("{}:{index}", state.message_id),
                                block.clone(),
                                &state.origin,
                            );
                            let _ = sink.send(StreamEvent::ItemAdded(item)).await;
                        }
                        if kind == "text" && state.text_run.is_none() {
                            let item = Item::Message(Message {
                                kind: MessageTag::Message,
                                native_step: None,
                                role: Role::Assistant,
                                content: vec![],
                                phase: None,
                                id: Some(format!("{}:{index}", state.message_id)),
                            });
                            let _ = sink.send(StreamEvent::ItemAdded(item)).await;
                        }
                        if kind == "tool_use" {
                            let item = Item::FunctionCall(FunctionCall {
                                kind: FunctionCallTag::FunctionCall,
                                native_step: None,
                                call_id: open.id.clone(),
                                name: open.name.clone(),
                                arguments: String::new(),
                                id: Some(open.id.clone()),
                            });
                            let _ = sink.send(StreamEvent::ItemAdded(item)).await;
                        }
                        state.open.push((index, open));
                    }
                    "content_block_delta" => {
                        let index = event["index"].as_u64().unwrap_or(0);
                        let delta = &event["delta"];
                        let item_id = state.text_id(index);
                        if let Some((_, block)) = state.open.iter_mut().find(|(i, _)| *i == index) {
                            match delta["type"].as_str().unwrap_or("") {
                                "text_delta" => {
                                    let text = delta["text"].as_str().unwrap_or("").to_owned();
                                    block.text.push_str(&text);
                                    let _ = sink
                                        .send(StreamEvent::TextDelta {
                                            item_id,
                                            delta: text,
                                        })
                                        .await;
                                }
                                "thinking_delta" => {
                                    let text = delta["thinking"].as_str().unwrap_or("").to_owned();
                                    block.text.push_str(&text);
                                    let _ = sink
                                        .send(StreamEvent::ReasoningDelta {
                                            item_id,
                                            delta: text,
                                        })
                                        .await;
                                }
                                "input_json_delta" => {
                                    let text =
                                        delta["partial_json"].as_str().unwrap_or("").to_owned();
                                    block.json.push_str(&text);
                                    if block.kind == "tool_use" {
                                        let _ = sink
                                            .send(StreamEvent::ArgumentsDelta {
                                                item_id: block.id.clone(),
                                                delta: text,
                                            })
                                            .await;
                                    }
                                }
                                "citations_delta" => {
                                    block.citations.push(delta["citation"].clone());
                                }
                                "signature_delta" => {
                                    block
                                        .signature
                                        .push_str(delta["signature"].as_str().unwrap_or(""));
                                }
                                _ => {}
                            }
                        }
                    }
                    "content_block_stop" => {
                        let index = event["index"].as_u64().unwrap_or(0);
                        if let Some(position) = state.open.iter().position(|(i, _)| *i == index) {
                            let (_, block) = state.open.remove(position);
                            if let Some(item) = state.close(index, block) {
                                let _ = sink.send(StreamEvent::ItemDone(item)).await;
                            }
                        }
                    }
                    "message_delta" => {
                        let usage = &event["usage"];
                        state.usage.output_tokens = usage["output_tokens"].as_u64().unwrap_or(0);
                        if let Some(searches) =
                            usage["server_tool_use"]["web_search_requests"].as_u64()
                        {
                            state.usage.web_search_requests = searches;
                        }
                        // Server tools add input during the response; the
                        // final counts here supersede `message_start`'s.
                        if let Some(input) = usage["input_tokens"].as_u64().filter(|n| *n > 0) {
                            let read = usage["cache_read_input_tokens"].as_u64().unwrap_or(0);
                            let written =
                                usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                            state.usage.input_tokens = input + read + written;
                            state.usage.cached_input_tokens = read;
                            state.usage.cache_creation_input_tokens = written;
                        }
                        if let Some(reason) = event["delta"]["stop_reason"].as_str() {
                            state.stop_reason = reason.to_owned();
                        }
                        // A later `message_delta` may carry usage alone.
                        let details = &event["delta"]["stop_details"];
                        if details.is_object() {
                            state.stop_details = details.clone();
                        }
                    }
                    "message_stop" => {
                        if state.stop_reason == "max_tokens" {
                            for (index, block) in std::mem::take(&mut state.open) {
                                if let Some(item) = state.close(index, block) {
                                    let _ = sink.send(StreamEvent::ItemDone(item)).await;
                                }
                            }
                        }
                        if let Some(item) = state.end_text_run() {
                            let _ = sink.send(StreamEvent::ItemDone(item)).await;
                        }
                        if state.message_id.is_empty() || !state.open.is_empty() {
                            return Err(RequestError::Terminal(
                                "message_stop before message_start or content_block_stop".into(),
                            ));
                        }
                        let paused = state.stop_reason == "pause_turn";
                        let truncated = match state.stop_reason.as_str() {
                            "end_turn" | "tool_use" | "stop_sequence" | "pause_turn" => false,
                            "max_tokens" => true,
                            "model_context_window_exceeded" => {
                                return Err(RequestError::ContextLimit(
                                    "Claude stopped at the context window limit".into(),
                                ));
                            }
                            reason => {
                                // The endpoint chose this name too: it is
                                // repeated only as an identifier.
                                let reason = match reason {
                                    "" => "none",
                                    reason => identifier(reason),
                                };
                                let category = stop_category(&state.stop_details);
                                warn!(
                                    model = %state.origin.model,
                                    base_url = %state.origin.base_url,
                                    response = %state.message_id,
                                    stop_reason = reason,
                                    category = category.unwrap_or("none"),
                                    "Claude stopped before finishing"
                                );
                                let category = category
                                    .map(|category| format!(", category {category:?}"))
                                    .unwrap_or_default();
                                return Err(RequestError::Terminal(format!(
                                    "Claude stopped before finishing (stop_reason {reason:?}{category}); the partial reply was discarded"
                                )));
                            }
                        };
                        if truncated {
                            state.truncate();
                        }
                        if paused {
                            state.items.push(Item::Other(state.origin.record(
                                crate::hosted_search::ANTHROPIC_PAUSE,
                                format!("{}:pause", state.message_id),
                            )));
                        }
                        state.usage.total_tokens =
                            state.usage.input_tokens + state.usage.output_tokens;
                        let _ = sink
                            .send(StreamEvent::Completed {
                                usage: state.usage.clone(),
                                response_id: state.message_id.clone(),
                            })
                            .await;
                        return Ok(Completion {
                            items: state.items,
                            usage: state.usage,
                            response_id: state.message_id,
                            truncated,
                            paused,
                            account: None,
                        });
                    }
                    "error" => {
                        let message = event["error"]["message"]
                            .as_str()
                            .unwrap_or("response failed")
                            .to_owned();
                        let kind = event["error"]["type"].as_str();
                        let _ = sink.send(StreamEvent::Failed(message.clone())).await;
                        return Err(match kind {
                            Some("overloaded_error") => RequestError::RateLimited {
                                message,
                                after: None,
                                scope: BusyScope::Service,
                            },
                            Some("rate_limit_error") => RequestError::RateLimited {
                                message,
                                after: None,
                                scope: BusyScope::Account,
                            },
                            Some("api_error") => retryable(message),
                            _ => RequestError::Terminal(message),
                        });
                    }
                    _ => {}
                }
                if matches!(
                    event_type,
                    "content_block_start"
                        | "content_block_delta"
                        | "content_block_stop"
                        | "message_delta"
                        | "message_stop"
                ) {
                    phase = if state.has_open_thinking() {
                        StreamPhase::Thinking
                    } else {
                        StreamPhase::Idle
                    };
                    last_event_at = tokio::time::Instant::now();
                    deadline = last_event_at + self.retry.stream_timeout(phase);
                }
            }
        }
        Err(retryable("stream ended before message_stop".to_owned()))
    }
}

/// The policy area a refusal's `stop_details` names, such as `cyber` or
/// `reasoning_extraction`, for the log and the error the thread reads:
/// `None` when it names none, and otherwise as `identifier` repeats it. The
/// `explanation` beside the category is free text and is not read.
fn stop_category(stop_details: &Value) -> Option<&str> {
    stop_details["category"].as_str().map(identifier)
}

/// `name`, an endpoint's name for something such as a stop reason or a
/// refusal's category, as the log and the error the thread reads repeat it:
/// itself when it is a short lowercase identifier (ASCII lowercase, digits
/// and `_`, at most 64 bytes), as every documented one is, and
/// `unrecognized` otherwise, so that an endpoint cannot word either.
fn identifier(name: &str) -> &str {
    let plain = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
    if plain { name } else { "unrecognized" }
}

fn retryable(message: String) -> RequestError {
    RequestError::Retryable {
        message,
        after: None,
    }
}

#[derive(Default)]
struct Blocks {
    message_id: String,
    /// Stamped on the server tool records this response produces.
    origin: Origin,
    usage: Usage,
    items: Vec<Item>,
    open: Vec<(u64, OpenBlock)>,
    stop_reason: String,
    /// The `stop_details` of a response Claude's classifiers stopped
    /// (`stop_reason` `refusal`), whose `category` names the policy area,
    /// such as `cyber` or `reasoning_extraction`, or is null when the
    /// refusal maps to none. Null for any other response.
    stop_details: Value,
    /// The last closed block was a `tool_use` with no input deltas.
    empty_call: Option<String>,
    /// Consecutive text blocks, one assistant message: citations split an
    /// answer into several blocks, and the reply is the whole answer. It
    /// closes when another kind of block starts or the response ends.
    text_run: Option<Message>,
}

impl Blocks {
    fn has_open_thinking(&self) -> bool {
        self.open
            .iter()
            .any(|(_, block)| matches!(block.kind.as_str(), "thinking" | "redacted_thinking"))
    }

    fn close(&mut self, index: u64, block: OpenBlock) -> Option<Item> {
        self.empty_call =
            (block.kind == "tool_use" && block.json.is_empty()).then(|| block.id.clone());
        let item = block.into_item(format!("{}:{index}", self.message_id), &self.origin)?;
        if let Item::Message(message) = item {
            match &mut self.text_run {
                Some(run) => run.content.extend(message.content),
                None => self.text_run = Some(message),
            }
            return None;
        }
        self.items.push(item.clone());
        Some(item)
    }

    /// The id text block `index` streams under: the open text run's, when
    /// one is open.
    fn text_id(&self, index: u64) -> String {
        self.text_run
            .as_ref()
            .and_then(|run| run.id.clone())
            .unwrap_or_else(|| format!("{}:{index}", self.message_id))
    }

    /// Ends the text run, as its finished message.
    fn end_text_run(&mut self) -> Option<Item> {
        let item = Item::Message(self.text_run.take()?);
        self.items.push(item.clone());
        Some(item)
    }

    /// Drops thinking the cut left unsigned, and blanks the input of a final
    /// call cut off before its first input delta so it cannot run as `{}`.
    /// Server tool calls this response made that the cut left without a
    /// result are dropped with the calls they made: they cannot be
    /// replayed. Results for calls an earlier, paused response made stay;
    /// replay checks those against the whole history.
    fn truncate(&mut self) {
        drop_calls_left_unanswered(&mut self.items);
        self.items.retain(|item| {
            !matches!(item, Item::Reasoning(reasoning)
                if reasoning.encrypted_content.as_deref().is_none_or(str::is_empty))
        });
        if let Some(Item::FunctionCall(call)) = self.items.last_mut()
            && self.empty_call.as_deref() == Some(call.call_id.as_str())
        {
            call.arguments.clear();
        }
    }
}

/// Content block types with an item of their own; every other block is a
/// server-side tool's work, kept verbatim (`server_item`).
const KNOWN_BLOCKS: [&str; 4] = ["text", "tool_use", "thinking", "redacted_thinking"];

struct OpenBlock {
    kind: String,
    id: String,
    name: String,
    text: String,
    json: String,
    signature: String,
    data: String,
    citations: Vec<Value>,
    /// The block as `content_block_start` sent it.
    raw: Value,
}

/// Removes `server_tool_use` blocks among `items` with no result among
/// them, the calls they made (`caller.tool_id`), and those calls' results.
fn drop_calls_left_unanswered(items: &mut Vec<Item>) {
    let block = |item: &Item| match item {
        Item::Other(other) if other["type"] == crate::hosted_search::ANTHROPIC_BLOCK => {
            Some(other["block"].clone())
        }
        _ => None,
    };
    let blocks: Vec<Value> = items.iter().filter_map(block).collect();
    let answered: HashSet<&str> = blocks
        .iter()
        .filter_map(|block| block["tool_use_id"].as_str())
        .collect();
    let unanswered: HashSet<&str> = blocks
        .iter()
        .filter(|block| block["type"] == "server_tool_use")
        .filter_map(|block| block["id"].as_str())
        .filter(|id| !answered.contains(id))
        .collect();
    let dropped: HashSet<String> = blocks
        .iter()
        .filter(|block| block["type"] == "server_tool_use")
        .filter(|block| {
            block["id"]
                .as_str()
                .is_some_and(|id| unanswered.contains(id))
                || block["caller"]["tool_id"]
                    .as_str()
                    .is_some_and(|caller| unanswered.contains(caller))
        })
        .filter_map(|block| block["id"].as_str().map(str::to_owned))
        .collect();
    items.retain(|item| {
        block(item).is_none_or(|block| {
            !block["id"].as_str().is_some_and(|id| dropped.contains(id))
                && !block["tool_use_id"]
                    .as_str()
                    .is_some_and(|id| dropped.contains(id))
        })
    });
}

/// Removes server tool work that cannot be replayed: `server_tool_use`
/// blocks with no `*_tool_result` among `items`, results whose call is
/// missing (compaction summarized it away), and the blocks those calls made
/// (`caller.tool_id`) with their results.
fn drop_unfinished_server_calls(items: &mut Vec<Item>) {
    let block = |item: &Item| match item {
        Item::Other(other) if other["type"] == crate::hosted_search::ANTHROPIC_BLOCK => {
            Some(other["block"].clone())
        }
        _ => None,
    };
    let blocks: Vec<Value> = items.iter().filter_map(block).collect();
    let answered: HashSet<&str> = blocks
        .iter()
        .filter_map(|block| block["tool_use_id"].as_str())
        .collect();
    let exists_and_answered = |id: &str| {
        answered.contains(id)
            && blocks
                .iter()
                .any(|block| block["type"] == "server_tool_use" && block["id"].as_str() == Some(id))
    };
    // Calls that stay: answered, and made directly or by a call that stays
    // (server tools call one level deep: code execution runs searches).
    let kept: HashSet<&str> = blocks
        .iter()
        .filter(|block| block["type"] == "server_tool_use")
        .filter(|block| {
            block["caller"]["tool_id"]
                .as_str()
                .is_none_or(exists_and_answered)
        })
        .filter_map(|block| block["id"].as_str())
        .filter(|id| exists_and_answered(id))
        .collect();
    items.retain(|item| {
        block(item).is_none_or(|block| {
            let call_kept = |key: &str| block[key].as_str().is_none_or(|id| kept.contains(id));
            (block["type"] != "server_tool_use" || call_kept("id"))
                && call_kept("tool_use_id")
                && block["caller"]["tool_id"]
                    .as_str()
                    .is_none_or(|id| kept.contains(id))
        })
    });
}

/// The model and endpoint a Messages response came from. A server tool's
/// results carry content encrypted for the organization that ran the tool,
/// and the API refuses to decrypt it for any other organization. Which
/// organization serves a request follows from the endpoint and the model:
/// a gateway may use a separate key per model family. Server tool
/// records are stamped with their origin, and only a request with that
/// same origin receives them byte for byte; any other gets them as text
/// (`as_text`).
#[derive(Clone, Debug, Default)]
struct Origin {
    model: String,
    base_url: String,
}

impl Origin {
    /// A hosted record of `kind` with this origin.
    fn record(&self, kind: &str, id: String) -> Value {
        json!({"type": kind, "id": id, "model": self.model, "baseUrl": self.base_url})
    }

    /// Whether `record` came from this origin. Records written before
    /// origins were stamped have none, so they never match.
    fn produced(&self, record: &Value) -> bool {
        record["model"] == self.model.as_str() && record["baseUrl"] == self.base_url.as_str()
    }
}

/// A server tool block (`server_tool_use`, `web_search_tool_result`,
/// `code_execution_tool_result`, ...) stored exactly as received: a request
/// with the same origin must send it back byte for byte. `id` places it in
/// its response.
fn server_item(id: String, block: Value, origin: &Origin) -> Item {
    let mut record = origin.record(crate::hosted_search::ANTHROPIC_BLOCK, id);
    record["block"] = block;
    Item::Other(record)
}

/// A hosted record from another origin, as a request may send it. A server
/// tool block becomes assistant text in its place: the block without its
/// `encrypted_*` fields, so the model keeps what was called and found
/// (queries, result titles and URLs). A pause marker is dropped, since only
/// the model that paused can resume that response.
fn as_text(record: &Value) -> Option<Item> {
    if record["type"] != crate::hosted_search::ANTHROPIC_BLOCK {
        return None;
    }
    let mut block = record["block"].clone();
    without_encrypted(&mut block);
    Some(Item::Message(Message {
        kind: MessageTag::Message,
        native_step: None,
        role: Role::Assistant,
        content: vec![Content::output_text(format!(
            "[{} as text: its encrypted content cannot be sent to this model] {block}",
            block["type"].as_str().unwrap_or("server tool block"),
        ))],
        phase: None,
        id: record["id"].as_str().map(str::to_owned),
    }))
}

/// Removes every `encrypted_*` field from `value`, at any depth.
fn without_encrypted(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|key, _| !key.starts_with("encrypted_"));
            fields.values_mut().for_each(without_encrypted);
        }
        Value::Array(values) => values.iter_mut().for_each(without_encrypted),
        _ => {}
    }
}

/// An Anthropic citation in the `url_citation` shape OpenAI uses, for
/// display. Citations are not sent back.
fn url_citation(citation: &Value) -> Option<Value> {
    let url = citation["url"].as_str()?;
    Some(json!({
        "type": "url_citation",
        "url": url,
        "title": citation["title"],
        "cited_text": citation["cited_text"],
    }))
}

impl OpenBlock {
    fn into_item(self, item_id: String, origin: &Origin) -> Option<Item> {
        match self.kind.as_str() {
            "text" => Some(Item::Message(Message {
                kind: MessageTag::Message,
                native_step: None,
                role: Role::Assistant,
                content: vec![Content::OutputText {
                    text: self.text,
                    annotations: self.citations.iter().filter_map(url_citation).collect(),
                }],
                phase: None,
                id: Some(item_id),
            })),
            "tool_use" => Some(Item::FunctionCall(FunctionCall {
                kind: FunctionCallTag::FunctionCall,
                native_step: None,
                call_id: self.id.clone(),
                name: self.name,
                arguments: if self.json.is_empty() {
                    "{}".to_owned()
                } else {
                    self.json
                },
                id: Some(self.id),
            })),
            "thinking" => Some(Item::Reasoning(Reasoning {
                kind: ReasoningTag::Reasoning,
                content: Vec::new(),
                source: Some(ReasoningSource::Anthropic),
                native_step: None,
                id: item_id,
                summary: vec![json!({"type":"summary_text","text":self.text})],
                encrypted_content: Some(self.signature),
            })),
            "redacted_thinking" => Some(Item::Reasoning(Reasoning {
                kind: ReasoningTag::Reasoning,
                content: Vec::new(),
                source: Some(ReasoningSource::Anthropic),
                native_step: None,
                id: item_id,
                summary: vec![],
                encrypted_content: Some(format!("redacted:{}", self.data)),
            })),
            _ => {
                let mut block = self.raw;
                if let Ok(input) = serde_json::from_str::<Value>(&self.json) {
                    block["input"] = input;
                }
                Some(server_item(item_id, block, origin))
            }
        }
    }
}

impl ResponsesClient for MessagesClient {
    fn stream<'a>(
        &'a self,
        request: &'a Request,
        sink: EventSink,
    ) -> Pin<Box<dyn Future<Output = Result<Completion>> + Send + 'a>> {
        Box::pin(async move {
            // The request as it goes out: what an earlier request showed this
            // history cannot carry is left out from the start.
            let known = *self.left_out.lock();
            let base_url = &self.endpoint().base_url;
            let (body, left_out, confirmed) = {
                let (request, base_url) = (request.clone(), base_url.clone());
                tokio::task::spawn_blocking(move || {
                    let confirmed = known.filter(|known| {
                        known.through <= request.input.len()
                            && known.fingerprint == fingerprint(&request.input[..known.through])
                    });
                    let body = match confirmed {
                        Some(known) => {
                            body_and_left_out(&without_images(&request, known.through), &base_url)
                        }
                        None => body_and_left_out(&request, &base_url),
                    };
                    body.map(|(body, left_out)| (body, left_out, confirmed))
                })
                .await
                .context("preparing Messages API request")??
            };
            if !left_out.is_empty() {
                let _ = sink.send(StreamEvent::ImagesLeftOut(left_out)).await;
            }
            self.dialect.check_size(&body)?;
            // A request too large to send in time is sent again without its
            // images: their text stays, and each image becomes a note.
            let (body, lean, stalled, resends) = (
                &body,
                &OnceLock::new(),
                &AtomicBool::new(false),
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
                    let result = self
                        .stream_once(sent, sink, stalled, None, Some(resends))
                        .await;
                if result.is_err() && stalled.swap(false, Ordering::Relaxed) {
                    let stripped = without_images(request, request.input.len());
                    let base_url = base_url.clone();
                    let stripped =
                        tokio::task::spawn_blocking(move || body_at(&stripped, &base_url))
                            .await
                            .map_err(|error| RequestError::Terminal(format!("{error:#}")))?
                            .map_err(|error| RequestError::Terminal(format!("{error:#}")))?;
                    warn!(
                        model = %request.model,
                        images = image_blocks(sent),
                        "a request was too large to send in time; sending it again without its images"
                    );
                    let _ = lean.set(stripped);
                }
                result
            })
            .await;
            // A gateway that reserves credit for the whole `max_tokens` may
            // say the caller's credit covers a shorter reply: ask once for
            // at most that (`affordable_output`), with the body that went
            // out last.
            let sent = lean.get().unwrap_or(body);
            let affordable = result
                .as_ref()
                .err()
                .and_then(|error| error.downcast_ref())
                .and_then(crate::responses::affordable_output)
                .filter(|tokens| {
                    sent["max_tokens"]
                        .as_u64()
                        .is_none_or(|asked| *tokens < asked)
                });
            let result = match affordable {
                Some(tokens) => {
                    warn!(
                        base_url = %self.endpoint().base_url,
                        tokens,
                        "the credit covers a shorter reply; asking for at most that"
                    );
                    let mut shorter = sent.clone();
                    shorter["max_tokens"] = json!(tokens);
                    // The endpoint answered the first ask, so this one is
                    // not sent again without images.
                    let unused = &AtomicBool::new(false);
                    let shorter = &shorter;
                    with_retries_with(
                        &self.retry,
                        Some(sink),
                        self.backoff.as_deref(),
                        self.provider_name.as_deref(),
                        &request.model,
                        |_| self.stream_once(shorter, sink, unused, None, Some(resends)),
                    )
                    .await
                }
                None => result,
            };
            // Remembered only once the request got through without its
            // images: a failure after that says nothing about them.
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

/// The largest `max_tokens` the Messages API accepts for `model`, as its
/// over-limit error reports: 64k for the Claude 4.5 generation and 128k for
/// every later model, Sonnet 4.6 included.
fn max_tokens(model: &str) -> u64 {
    if model.contains("-4-5") {
        64_000
    } else {
        128_000
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::{
        item::FunctionCallOutputTag,
        responses::{AuthScheme, Credential},
    };

    fn call(id: &str) -> Item {
        Item::FunctionCall(FunctionCall {
            kind: FunctionCallTag::FunctionCall,
            native_step: None,
            call_id: id.into(),
            name: "bash".into(),
            arguments: r#"{"command":"ls"}"#.into(),
            id: Some(id.into()),
        })
    }

    #[test]
    fn tool_use_preserves_argument_insertion_order() {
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
            output("call_1", "ok"),
        ];
        let messages = messages(&items);
        let input = &messages[1]["content"][0]["input"];
        let keys: Vec<&str> = input
            .as_object()
            .expect("tool_use input object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec!["path", "old_string", "new_string", "replace_all"]
        );
    }

    fn output(id: &str, text: &str) -> Item {
        Item::FunctionCallOutput(crate::item::FunctionCallOutput {
            kind: FunctionCallOutputTag::FunctionCallOutput,
            is_error: false,
            call_id: id.into(),
            output: text.into(),
            capture: None,
            exit_code: None,
        })
    }

    fn assistant(text: &str) -> Item {
        Item::Message(Message {
            kind: MessageTag::Message,
            native_step: None,
            role: Role::Assistant,
            content: vec![Content::output_text(text)],
            phase: None,
            id: None,
        })
    }

    #[test]
    fn merges_roles_and_places_tool_results_immediately_after_tool_use() {
        let items = vec![
            Item::user_text("hi"),
            Item::Reasoning(Reasoning {
                kind: ReasoningTag::Reasoning,
                content: Vec::new(),
                source: None,
                native_step: None,
                id: "msg_r:0".into(),
                summary: vec![json!({"type":"summary_text","text":"hmm"})],
                encrypted_content: Some("sig".into()),
            }),
            assistant("running"),
            call("c1"),
            call("c2"),
            output("c1", "one"),
            output("c2", "two"),
            assistant("done"),
        ];
        let messages = messages(&items);
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[1]["role"], "assistant");
        let blocks = messages[1]["content"].as_array().unwrap();
        assert_eq!(blocks[0]["type"], "thinking");
        assert_eq!(blocks[0]["signature"], "sig");
        assert_eq!(blocks[1]["type"], "text");
        assert_eq!(blocks[2]["type"], "tool_use");
        assert_eq!(blocks[2]["input"]["command"], "ls");
        assert_eq!(messages[2]["role"], "user");
        let results = messages[2]["content"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["type"], "tool_result");
        assert_eq!(results[1]["tool_use_id"], "c2");
        assert_eq!(messages[3]["role"], "assistant");
    }

    #[test]
    fn recall_prompt_is_the_prefix_the_next_request_repeats() {
        let thinking = |id: &str| {
            Item::Reasoning(Reasoning {
                kind: ReasoningTag::Reasoning,
                content: Vec::new(),
                source: Some(ReasoningSource::Anthropic),
                native_step: None,
                id: id.into(),
                summary: vec![json!({"type":"summary_text","text":"hmm"})],
                encrypted_content: Some("sig".into()),
            })
        };
        let request = |input: Vec<Item>| Request {
            model: "claude-x".into(),
            instructions: "sys".into(),
            input,
            tools: Vec::new(),
            effort: None,
            thread: None,
            tools_read_only: false,
            force_tools_none: false,
            web_search: None,
        };
        let first = vec![
            Item::user_text("go"),
            thinking("msg_a:0"),
            assistant("done"),
        ];
        let recall = body(&request(first.clone())).unwrap();
        let mut second = first;
        second.push(thinking("msg_b:0"));
        let next = body(&request(second)).unwrap();
        let recall = recall["messages"].as_array().unwrap();
        assert_eq!(recall.len(), 3);
        assert_eq!(next["messages"].as_array().unwrap()[..3], recall[..]);
    }

    #[test]
    fn late_results_get_a_placeholder_and_are_rendered_as_text_later() {
        let items = vec![
            Item::user_text("go"),
            call("slow"),
            assistant("waiting"),
            Item::user_text("any news?"),
            output("slow", "late result"),
        ];
        let messages = messages(&items);
        assert_eq!(messages.len(), 3, "{messages:?}");
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["content"][0]["type"], "tool_use");
        assert_eq!(messages[1]["content"][1]["text"], "waiting");
        assert_eq!(messages[2]["role"], "user");
        let last = messages[2]["content"].as_array().unwrap();
        assert_eq!(last[0]["type"], "tool_result");
        assert_eq!(last[0]["content"], RUNNING_PLACEHOLDER);
        assert_eq!(last[1]["text"], "any news?");
        let late = last[2]["text"].as_str().unwrap();
        assert!(late.contains("late result"), "{late}");
        assert!(
            late.contains("`bash` call slow") && late.contains(r#""command":"ls""#),
            "a late result names the call it answers: {late}"
        );
    }

    #[test]
    fn a_running_call_keeps_one_tool_result_across_requests() {
        let mut history = vec![
            Item::user_text("go"),
            call("slow"),
            output("slow", RUNNING_PLACEHOLDER),
        ];
        let first = crate::context::request("claude-test", None, "", &history, &[], "t", None);
        let first = messages(&first.input);
        history.extend([assistant("waiting"), Item::user_text("any news?")]);
        let second = crate::context::request("claude-test", None, "", &history, &[], "t", None);
        let second = messages(&second.input);
        assert_eq!(second[..first.len()], first[..], "{second:?}");
        let results = second
            .iter()
            .flat_map(|message| message["content"].as_array().unwrap())
            .filter(|block| block["type"] == "tool_result")
            .count();
        assert_eq!(results, 1, "{second:?}");
        assert_eq!(second.last().unwrap()["content"][0]["text"], "any news?");
        let third = messages(
            &crate::context::request(
                "claude-test",
                None,
                "",
                &[history.as_slice(), &[assistant("still waiting")]].concat(),
                &[],
                "t",
                None,
            )
            .input,
        );
        assert_eq!(
            third[..second.len()],
            second[..],
            "the request after a wake keeps the running call's user message byte-identical: {third:?}"
        );
    }

    #[test]
    fn running_calls_keep_all_tool_results_before_late_output_text() {
        for running in [["slow", "new"], ["new", "slow"]] {
            let mut history = vec![
                Item::user_text("go"),
                call("slow"),
                Item::Reasoning(Reasoning {
                    kind: ReasoningTag::Reasoning,
                    content: Vec::new(),
                    source: None,
                    native_step: None,
                    id: "r".into(),
                    summary: vec![json!({"type":"summary_text","text":"continue"})],
                    encrypted_content: Some("sig".into()),
                }),
                call("new"),
            ];
            history.extend(running.map(|id| output(id, RUNNING_PLACEHOLDER)));
            let request =
                crate::context::request("claude-test", None, "", &history, &[], "test", None);
            let wire = messages(&request.input);
            let results = wire[2]["content"].as_array().unwrap();
            assert_eq!(results[0]["type"], "tool_result", "{wire:?}");
            assert_eq!(results[0]["tool_use_id"], "slow");
            assert_eq!(results[1]["type"], "tool_result", "{wire:?}");
            assert_eq!(results[1]["tool_use_id"], "new");
            assert_eq!(results[1]["content"], RUNNING_PLACEHOLDER);
            assert_eq!(
                results.len(),
                2,
                "each running call appears once: {results:?}"
            );
        }
    }

    #[test]
    fn completed_tool_results_precede_late_results_in_the_same_user_message() {
        let items = vec![
            Item::user_text("go"),
            call("slow"),
            Item::user_text("continue while waiting"),
            call("new"),
            output("slow", "late output"),
            output("new", "new output"),
        ];
        let wire = messages(&items);
        assert_eq!(wire[2]["content"][0]["tool_use_id"], "slow");
        assert_eq!(wire[2]["content"][0]["content"], RUNNING_PLACEHOLDER);
        let results = wire[4]["content"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["type"], "tool_result");
        assert_eq!(results[0]["tool_use_id"], "new");
        assert_eq!(results[0]["content"], "new output");
        assert_eq!(results[1]["type"], "text");
        assert!(results[1]["text"].as_str().unwrap().contains("late output"));
    }

    fn without_cache_markers(mut messages: Vec<Value>) -> Vec<Value> {
        for message in &mut messages {
            for block in message["content"].as_array_mut().unwrap() {
                block.as_object_mut().unwrap().remove("cache_control");
            }
        }
        messages
    }

    #[test]
    fn caching_keeps_the_previous_input_breakpoint_across_large_tool_batches() {
        let mut request = Request {
            model: "claude-test".into(),
            instructions: "Stable instructions".into(),
            input: vec![Item::user_text("Start")],
            tools: vec![json!({"type":"function","name":"bash","parameters":{"type":"object"}})],
            effort: None,
            thread: Some("cache-test".into()),
            tools_read_only: false,
            force_tools_none: false,
            web_search: None,
        };
        let first = body(&request).unwrap();
        for index in 0..25 {
            request.input.push(call(&format!("call-{index}")));
        }
        for index in 0..25 {
            request
                .input
                .push(output(&format!("call-{index}"), "result"));
        }
        let second = body(&request).unwrap();
        assert_eq!(first["system"], second["system"]);
        assert_eq!(first["tools"], second["tools"]);
        let breakpoint = json!({"type":"ephemeral","ttl":"1h"});
        assert_eq!(first["system"][0]["cache_control"], breakpoint);
        assert_eq!(
            first["messages"][0]["content"][0]["cache_control"],
            breakpoint
        );
        assert_eq!(
            second["messages"][0]["content"][0]["cache_control"],
            breakpoint
        );
        assert_eq!(
            second["messages"][2]["content"][24]["cache_control"],
            breakpoint
        );
        assert_eq!(
            second["messages"][1]["content"].as_array().unwrap().len(),
            25
        );
        assert_eq!(
            second["messages"][2]["content"].as_array().unwrap().len(),
            25
        );
        assert_eq!(
            without_cache_markers(second["messages"].as_array().unwrap().clone()),
            messages(&request.input)
        );
        assert_eq!(body(&request).unwrap(), second);
    }

    fn breakpoints(body: &Value) -> Vec<(usize, usize, Value)> {
        let mut found = Vec::new();
        for (message_index, message) in body["messages"].as_array().unwrap().iter().enumerate() {
            for (block_index, block) in message["content"].as_array().unwrap().iter().enumerate() {
                if block.get("cache_control").is_some() {
                    let mut settled = block.clone();
                    settled.as_object_mut().unwrap().remove("cache_control");
                    found.push((message_index, block_index, settled));
                }
            }
        }
        found
    }

    #[test]
    fn caching_never_marks_a_running_placeholder() {
        let history = vec![
            Item::user_text("Start"),
            call("fast"),
            call("slow"),
            output("fast", "fast result"),
            output("slow", RUNNING_PLACEHOLDER),
        ];
        let request = |input: Vec<Item>| Request {
            model: "claude-test".into(),
            instructions: "Stable instructions".into(),
            input,
            tools: vec![],
            effort: None,
            thread: Some("cache-test".into()),
            tools_read_only: false,
            force_tools_none: false,
            web_search: None,
        };
        let waiting = body(&request(history.clone())).unwrap();
        let waiting_marks = breakpoints(&waiting);
        assert_eq!(waiting_marks.len(), 2, "{waiting:#}");
        assert!(
            waiting_marks
                .iter()
                .all(|(_, _, block)| !is_placeholder(block)),
            "{waiting_marks:?}"
        );
        let newest = waiting_marks.last().unwrap().clone();
        assert_eq!(newest.2["tool_use_id"], "fast", "{waiting_marks:?}");
        let waiting_messages =
            without_cache_markers(waiting["messages"].as_array().unwrap().clone());
        assert_eq!(
            waiting_messages[2]["content"].as_array().unwrap().len(),
            2,
            "the fast result and the slow placeholder share the user turn: {waiting_messages:#?}"
        );
        let (newest_message, newest_block, _) = newest.clone();
        let settled_prefix = |messages: &[Value]| {
            let mut prefix = messages[..newest_message].to_vec();
            let mut last = messages[newest_message].clone();
            last["content"] = json!(last["content"].as_array().unwrap()[..=newest_block].to_vec());
            prefix.push(last);
            prefix
        };
        let mut after_turn = history.clone();
        after_turn.push(assistant("Both done?"));
        after_turn.push(output("slow", "slow result"));
        let mut during_turn = history.clone();
        during_turn.push(output("slow", "slow result"));
        during_turn.push(assistant("Both done?"));
        for (label, later, remarked) in [
            ("slow result after the assistant turn", after_turn, true),
            ("slow result before the assistant turn", during_turn, false),
        ] {
            let later = body(&request(later)).unwrap();
            assert_eq!(
                breakpoints(&later).contains(&newest),
                remarked,
                "{label}: {:?}",
                breakpoints(&later)
            );
            let later_messages =
                without_cache_markers(later["messages"].as_array().unwrap().clone());
            assert_eq!(
                settled_prefix(&waiting_messages),
                settled_prefix(&later_messages),
                "{label}: the prefix through the marked block is byte-identical"
            );
        }
        let only_placeholders = body(&request(vec![
            Item::user_text("Start"),
            call("slow"),
            Item::function_call_output("slow", RUNNING_PLACEHOLDER),
        ]))
        .unwrap();
        let marks = breakpoints(&only_placeholders);
        assert_eq!(marks.len(), 1, "{only_placeholders:#}");
        assert_eq!(marks[0].2["text"], "Start");
    }

    #[test]
    fn whitespace_only_text_is_never_sent() {
        let request = Request {
            model: "claude-test".into(),
            instructions: String::new(),
            input: vec![
                Item::user_text("go"),
                // A reply that opened with only a newline before its call.
                assistant("\n\n"),
                call("look"),
                output("look", "found it"),
                assistant(" \t\n"),
                Item::user_text("\n"),
                Item::user_text("and now?"),
            ],
            tools: vec![],
            effort: None,
            thread: None,
            tools_read_only: false,
            force_tools_none: false,
            web_search: None,
        };
        let built = body(&request).unwrap();
        let wire = built["messages"].as_array().unwrap();
        for message in wire {
            for block in message["content"].as_array().unwrap() {
                if block["type"] == "text" {
                    assert!(
                        !block["text"].as_str().unwrap().trim().is_empty(),
                        "{built:#}"
                    );
                }
            }
        }
        // The call keeps its result right after it, and roles still alternate.
        let roles: Vec<&str> = wire.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["user", "assistant", "user"], "{built:#}");
        assert_eq!(wire[1]["content"][0]["type"], "tool_use");
        assert_eq!(wire[2]["content"][0]["type"], "tool_result");
        assert_eq!(
            wire[2]["content"].as_array().unwrap().last().unwrap()["text"],
            "and now?"
        );
    }

    #[test]
    fn requests_resume_after_assistant_text_without_prefill() {
        for input in [
            vec![Item::user_text("go"), assistant("Checking the result")],
            vec![
                Item::user_text("go"),
                call("slow"),
                Item::user_text("Tool is still running"),
                output("slow", "completed"),
                assistant("Waiting for the result"),
            ],
        ] {
            let request = Request {
                model: "claude-test".into(),
                instructions: String::new(),
                input,
                tools: vec![],
                effort: None,
                thread: None,
                tools_read_only: false,
                force_tools_none: false,
                web_search: None,
            };
            let history = messages(&request.input);
            let built = body(&request).unwrap();
            let wire = built["messages"].as_array().unwrap();
            assert_eq!(wire.last().unwrap()["role"], "user");
            assert_eq!(wire.len(), history.len() + 1);
            assert_eq!(
                without_cache_markers(wire[..history.len()].to_vec()),
                history
            );
            assert_eq!(body(&request).unwrap(), built);
        }
    }

    #[test]
    fn requests_preserve_existing_user_and_tool_result_endings() {
        for input in [
            vec![Item::user_text("go")],
            vec![Item::user_text("go"), call("c1"), output("c1", "done")],
            vec![Item::user_text("go"), call("running")],
            vec![
                Item::user_text("go"),
                assistant("Done"),
                Item::developer_text("Inspect newly delivered results"),
            ],
        ] {
            let request = Request {
                model: "claude-test".into(),
                instructions: String::new(),
                input,
                tools: vec![],
                effort: None,
                thread: None,
                tools_read_only: false,
                force_tools_none: false,
                web_search: None,
            };
            let built = body(&request).unwrap();
            assert_eq!(
                without_cache_markers(built["messages"].as_array().unwrap().clone()),
                messages(&request.input)
            );
            assert_eq!(
                built["messages"].as_array().unwrap().last().unwrap()["role"],
                "user"
            );
        }
    }

    #[test]
    fn body_uses_adaptive_thinking_with_effort_and_tools_as_input_schema() {
        let request = Request {
            model: "claude-x".into(),
            instructions: "sys".into(),
            input: vec![Item::user_text("hi")],
            tools: vec![
                json!({"type":"function","name":"bash","description":"run","parameters":{"type":"object"}}),
            ],
            effort: Some("high".into()),
            thread: None,
            tools_read_only: false,
            force_tools_none: false,
            web_search: None,
        };
        let built = body(&request).unwrap();
        assert_eq!(built["system"], "sys");
        assert_eq!(
            built["thinking"],
            json!({
                "type": "adaptive",
                "display": "summarized",
                "block_binding": {"prefix_mismatch_behavior": "drop_block"},
            })
        );
        assert_eq!(built["output_config"]["effort"], "high");
        assert_eq!(built["max_tokens"], 128_000);
        for (model, ceiling) in [
            ("claude-opus-5-5", 128_000),
            ("claude-opus-4-6", 128_000),
            ("claude-sonnet-4-6", 128_000),
            ("claude-opus-4-5-20251101", 64_000),
            ("claude-haiku-4-5-20251001", 64_000),
        ] {
            let built = body(&Request {
                model: model.into(),
                ..request.clone()
            })
            .unwrap();
            assert_eq!(built["max_tokens"], ceiling, "{model}");
        }
        assert_eq!(built["tools"][0]["input_schema"]["type"], "object");
        let plain = body(&Request {
            effort: None,
            ..request
        })
        .unwrap();
        assert_eq!(plain["thinking"]["type"], "adaptive");
        assert!(plain.get("output_config").is_none());
    }

    #[test]
    fn thread_requests_mark_system_and_the_last_two_user_messages_for_caching() {
        let request = Request {
            model: "claude-x".into(),
            instructions: "sys".into(),
            input: vec![
                Item::user_text("first"),
                assistant("one"),
                call("a"),
                output("a", "done"),
                assistant("two"),
                Item::user_text("latest"),
            ],
            tools: Vec::new(),
            effort: None,
            thread: Some("t-1".into()),
            tools_read_only: false,
            force_tools_none: false,
            web_search: None,
        };
        let built = body(&request).unwrap();
        let breakpoint = json!({"type": "ephemeral", "ttl": "1h"});
        assert_eq!(
            built["system"],
            json!([{"type": "text", "text": "sys", "cache_control": breakpoint}])
        );
        let marked: Vec<(String, String)> = built["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| {
                message["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|block| block.get("cache_control").is_some())
                    .map(|block| {
                        assert_eq!(block["cache_control"], breakpoint);
                        (
                            message["role"].as_str().unwrap().to_owned(),
                            block["type"].as_str().unwrap().to_owned(),
                        )
                    })
            })
            .collect();
        assert_eq!(
            marked,
            [
                ("user".to_owned(), "tool_result".to_owned()),
                ("user".to_owned(), "text".to_owned())
            ]
        );
        let untracked = body(&Request {
            thread: None,
            tools_read_only: false,
            force_tools_none: false,
            web_search: None,
            ..request
        })
        .unwrap();
        assert!(!untracked.to_string().contains("cache_control"));
    }

    fn image_content(width: u32, height: u32, format: ImageFormat) -> Content {
        let image = image::DynamicImage::new_rgb8(width, height);
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, format).unwrap();
        Content::InputImage {
            image_url: format!(
                "data:{};base64,{}",
                format.to_mime_type(),
                STANDARD.encode(bytes.into_inner())
            ),
        }
    }

    #[test]
    fn image_requests_resize_history_and_new_images_without_changing_stored_content() {
        let mut history = Item::user_text("Earlier screenshot");
        let Item::Message(message) = &mut history else {
            unreachable!()
        };
        message
            .content
            .push(image_content(2400, 1200, ImageFormat::Png));
        let mut latest = Item::user_text("Compare screenshots");
        let Item::Message(message) = &mut latest else {
            unreachable!()
        };
        message
            .content
            .push(image_content(1200, 2400, ImageFormat::Jpeg));
        for _ in 0..19 {
            message
                .content
                .push(image_content(20, 10, ImageFormat::Png));
        }
        let request = Request {
            model: "claude-test".into(),
            instructions: String::new(),
            input: vec![history, assistant("Reviewed"), latest],
            tools: vec![],
            effort: None,
            thread: None,
            tools_read_only: false,
            force_tools_none: false,
            web_search: None,
        };
        let original = serde_json::to_value(&request.input).unwrap();
        let built = body(&request).unwrap();
        let sources: Vec<_> = built["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| message["content"].as_array().unwrap())
            .filter(|block| block["type"] == "image")
            .map(|block| &block["source"])
            .collect();
        assert_eq!(sources.len(), 21);
        for (index, source) in sources.iter().enumerate() {
            let bytes = STANDARD.decode(source["data"].as_str().unwrap()).unwrap();
            let dimensions = ImageReader::new(Cursor::new(bytes))
                .with_guessed_format()
                .unwrap()
                .into_dimensions()
                .unwrap();
            assert_eq!(
                dimensions,
                match index {
                    0 => (2000, 1000),
                    1 => (1000, 2000),
                    _ => (20, 10),
                }
            );
            // The two resized pictures hide nothing, so they go as JPEG; the rest go as they are.
            assert_eq!(
                source["media_type"],
                if index < 2 { "image/jpeg" } else { "image/png" }
            );
        }
        assert_eq!(serde_json::to_value(&request.input).unwrap(), original);
    }

    #[test]
    fn image_sources_at_the_limit_keep_their_original_encoding() {
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Gif,
            ImageFormat::WebP,
        ] {
            let original =
                content_block(&image_content(2000, 10, format)).unwrap()["source"].clone();
            let mut source = original.clone();
            resize_image_source(&mut source).unwrap();
            assert_eq!(source, original);
        }
    }

    #[test]
    fn a_sliver_keeps_its_pixels_and_is_padded_with_white() {
        let sliver = image::RgbImage::from_pixel(9, 2000, image::Rgb([10, 20, 30]));
        let mut png = Cursor::new(Vec::new());
        sliver.write_to(&mut png, ImageFormat::Png).unwrap();
        let (media_type, sent) = resize_image_bytes(png.get_ref()).unwrap();
        assert_eq!(media_type, "image/png");
        let sent = image::load_from_memory(&sent.unwrap()).unwrap().to_rgb8();
        assert_eq!(sent.dimensions(), (10, 2000));
        assert_eq!(sent.get_pixel(8, 1999).0, [10, 20, 30]);
        assert_eq!(sent.get_pixel(9, 0).0, [255, 255, 255]);
    }

    #[test]
    fn a_float_tiff_goes_as_an_eight_bit_png() {
        let float = image::DynamicImage::ImageRgb32F(image::Rgb32FImage::from_pixel(
            8,
            6,
            image::Rgb([1.0, 0.5, 0.0]),
        ));
        let mut tiff = Cursor::new(Vec::new());
        float.write_to(&mut tiff, ImageFormat::Tiff).unwrap();
        let (media_type, sent) = resize_image_bytes(tiff.get_ref()).unwrap();
        assert_eq!(media_type, "image/png");
        let sent = image::load_from_memory(&sent.unwrap()).unwrap();
        assert_eq!(sent.color(), image::ColorType::Rgb8);
        assert_eq!(sent.to_rgb8().get_pixel(0, 0).0[0], 255);
    }

    /// Scaled before it is padded: padding a million pixels long would take
    /// gigabytes.
    #[test]
    fn a_very_long_sliver_is_scaled_then_padded() {
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::new_luma8(1_000_000, 1)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let (media_type, sent) = resize_image_bytes(png.get_ref()).unwrap();
        assert_eq!(media_type, "image/jpeg");
        let sent = image::load_from_memory(&sent.unwrap()).unwrap();
        assert_eq!((sent.width(), sent.height()), (2000, 10));
    }

    #[test]
    fn detailed_images_stay_within_dimension_and_byte_limits() {
        let mut seed = 42_u32;
        let image = image::RgbImage::from_fn(2001, 2000, |_, _| {
            image::Rgb(std::array::from_fn(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            }))
        });
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 60)
            .encode_image(&image)
            .unwrap();
        assert!(jpeg.len() < 5_000_000);
        let decoded = image::load_from_memory(&jpeg).unwrap();
        let mut png = Cursor::new(Vec::new());
        decoded
            .resize(2000, 2000, FilterType::Triangle)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        assert!(png.get_ref().len() > 5_000_000);
        for (bytes, media_type) in [(jpeg, "image/jpeg"), (png.into_inner(), "image/png")] {
            let mut source =
                json!({"type":"base64","media_type":media_type,"data":STANDARD.encode(bytes)});
            resize_image_source(&mut source).unwrap();
            let bytes = STANDARD.decode(source["data"].as_str().unwrap()).unwrap();
            assert!(bytes.len() <= 5_000_000);
            let image = image::load_from_memory(&bytes).unwrap();
            assert!(image.width() <= 2000 && image.height() <= 2000);
            assert!(image.width() > 0 && image.height() > 0);
        }
    }

    fn image_request(image_url: String) -> Request {
        let mut item = Item::user_text("Screenshot");
        let Item::Message(message) = &mut item else {
            unreachable!()
        };
        message.content.push(Content::InputImage { image_url });
        Request {
            model: "claude-test".into(),
            instructions: String::new(),
            input: vec![item],
            tools: vec![],
            effort: None,
            thread: None,
            tools_read_only: false,
            force_tools_none: false,
            web_search: None,
        }
    }

    #[test]
    fn an_image_labelled_with_the_wrong_media_type_is_sent_as_what_its_bytes_are() {
        let Content::InputImage { image_url } = image_content(20, 10, ImageFormat::Png) else {
            unreachable!()
        };
        let mislabelled = image_url.replacen("image/png", "image/jpeg", 1);
        let built = body(&image_request(mislabelled)).unwrap();
        assert_eq!(built["messages"][0]["content"][1]["type"], "image");
        assert_eq!(
            built["messages"][0]["content"][1]["source"]["media_type"],
            "image/png"
        );
    }

    #[test]
    fn an_image_that_cannot_be_read_becomes_a_note_and_the_request_still_builds() {
        let Content::InputImage { image_url: whole } = image_content(64, 64, ImageFormat::Png)
        else {
            unreachable!()
        };
        // Its header reads; its pixels are cut off.
        let (head, data) = whole.split_at("data:image/png;base64,".len());
        let truncated = format!("{head}{}", &data[..data.len() / 8 * 4]);
        for image_url in [
            truncated,
            "data:image/png;base64,AAAA".to_owned(),
            format!(
                "data:image/png;base64,{}",
                STANDARD.encode(b"BM not a supported image")
            ),
        ] {
            let (built, left_out) =
                body_and_left_out(&image_request(image_url.clone()), "").unwrap();
            let block = &built["messages"][0]["content"][1];
            assert_eq!(block["type"], "text", "{block}");
            assert!(
                block["text"]
                    .as_str()
                    .unwrap()
                    .contains("could not be sent")
            );
            assert_eq!(left_out, [crate::images::image_key(&image_url)]);
        }
        let Content::InputImage { image_url } = image_content(64, 64, ImageFormat::Png) else {
            unreachable!()
        };
        let (_, left_out) = body_and_left_out(&image_request(image_url), "").unwrap();
        assert!(left_out.is_empty(), "an image that is sent is not reported");
    }

    /// A picture no encoder can make smaller.
    fn noise(width: u32, height: u32) -> image::RgbImage {
        let mut seed = 99_u32;
        image::RgbImage::from_fn(width, height, |_, _| {
            image::Rgb(std::array::from_fn(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            }))
        })
    }

    /// A photograph-like picture: every pixel differs from its neighbours.
    fn photograph(width: u32, height: u32) -> image::RgbImage {
        let mut seed = 7_u32;
        image::RgbImage::from_fn(width, height, |x, y| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            image::Rgb([(x / 8) as u8, (y / 8) as u8, (seed % 48) as u8])
        })
    }

    fn data_url(image: &image::DynamicImage, format: ImageFormat) -> String {
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, format).unwrap();
        format!(
            "data:{};base64,{}",
            format.to_mime_type(),
            STANDARD.encode(bytes.into_inner())
        )
    }

    fn sent_image(image_url: String) -> (String, Vec<u8>) {
        let built = body(&image_request(image_url)).unwrap();
        let source = &built["messages"][0]["content"][1]["source"];
        (
            source["media_type"].as_str().unwrap().to_owned(),
            STANDARD.decode(source["data"].as_str().unwrap()).unwrap(),
        )
    }

    #[test]
    fn a_large_photograph_is_sent_as_a_jpeg_and_a_see_through_picture_as_a_png() {
        let photo = image::DynamicImage::ImageRgb8(photograph(2400, 1800));
        let (media_type, bytes) = sent_image(data_url(&photo, ImageFormat::Jpeg));
        assert_eq!(media_type, "image/jpeg");
        let sent = image::load_from_memory(&bytes).unwrap();
        assert_eq!((sent.width(), sent.height()), (2000, 1500));
        let mut as_png = Cursor::new(Vec::new());
        sent.write_to(&mut as_png, ImageFormat::Png).unwrap();
        assert!(
            bytes.len() * 2 < as_png.get_ref().len(),
            "the JPEG is {} bytes and the same picture as a PNG {}",
            bytes.len(),
            as_png.get_ref().len()
        );

        // A screenshot saved with an alpha channel that hides nothing is a photograph too.
        let opaque = image::DynamicImage::ImageRgba8(photo.to_rgba8());
        assert_eq!(
            sent_image(data_url(&opaque, ImageFormat::Png)).0,
            "image/jpeg"
        );

        // A picture over the byte limit alone is not enlarged to the dimension limit.
        let heavy = data_url(
            &image::DynamicImage::ImageRgb8(noise(1500, 1500)),
            ImageFormat::Png,
        );
        assert!(heavy.len() * 3 / 4 > 5_000_000, "{}", heavy.len());
        let (media_type, bytes) = sent_image(heavy);
        assert_eq!(media_type, "image/jpeg");
        assert!(bytes.len() <= 5_000_000, "{}", bytes.len());
        let sent = image::load_from_memory(&bytes).unwrap();
        assert_eq!(
            (sent.width(), sent.height()),
            (1500, 1500),
            "{}",
            bytes.len()
        );

        let mut clear = photo.to_rgba8();
        clear.put_pixel(3, 3, image::Rgba([0, 0, 0, 0]));
        let (media_type, bytes) = sent_image(data_url(
            &image::DynamicImage::ImageRgba8(clear),
            ImageFormat::Png,
        ));
        assert_eq!(media_type, "image/png");
        let sent = image::load_from_memory(&bytes).unwrap();
        assert!(sent.color().has_alpha());
        assert!(sent.width() <= 2000 && sent.height() <= 2000);
    }

    const ANSWER: &str = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"usage\":{\"input_tokens\":1}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );

    /// A request larger than this is left unread unless it is answered, as
    /// an upload too slow to finish would leave it.
    const READ_LIMIT: usize = 1 << 20;

    #[derive(Clone, Copy)]
    enum Reply {
        /// Never answers.
        Silent,
        /// Answers that the request did not arrive in time.
        Late,
        /// Closes the connection.
        Cut,
        Answer,
    }

    struct MockEndpoint {
        endpoint: Endpoint,
        seen: Arc<Mutex<Vec<Value>>>,
        stalled: Arc<tokio::sync::Notify>,
    }

    async fn endpoint(replies: Vec<Reply>) -> MockEndpoint {
        serving(Arc::new(Mutex::new(replies.into()))).await
    }

    /// Gives one connection each reply in order, and the last one to every
    /// further connection. Records each request body, or null for one left
    /// unread. Connections closed before a request arrives are ignored rather
    /// than killing the listener, and `Reply::Silent` notifies `stalled` once
    /// the request has been recorded and parked.
    async fn serving(replies: Arc<Mutex<std::collections::VecDeque<Reply>>>) -> MockEndpoint {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stalled = Arc::new(tokio::sync::Notify::new());
        let record = seen.clone();
        let stalled_tx = stalled.clone();
        tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut request = Vec::new();
                let mut buffer = vec![0; 1 << 16];
                let Some((head, length)) = (loop {
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => break None,
                        Ok(count) => request.extend_from_slice(&buffer[..count]),
                    }
                    let Some(head) = request.windows(4).position(|part| part == b"\r\n\r\n") else {
                        continue;
                    };
                    let length: usize = String::from_utf8_lossy(&request[..head])
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|value| value.trim().parse().unwrap())
                        })
                        .unwrap();
                    break Some((head + 4, length));
                }) else {
                    continue;
                };
                let reply = *replies.lock().front().unwrap();
                if length > READ_LIMIT && !matches!(reply, Reply::Answer) {
                    record.lock().push(Value::Null);
                } else {
                    let mut complete = true;
                    while request.len() < head + length {
                        match socket.read(&mut buffer).await {
                            Ok(0) | Err(_) => {
                                complete = false;
                                break;
                            }
                            Ok(count) => request.extend_from_slice(&buffer[..count]),
                        }
                    }
                    if !complete {
                        continue;
                    }
                    let body = serde_json::from_slice(&request[head..head + length]).unwrap();
                    record.lock().push(body);
                }
                {
                    let mut replies = replies.lock();
                    if replies.len() > 1 {
                        let _ = replies.pop_front();
                    }
                }
                let response = match reply {
                    Reply::Silent => {
                        held.push(socket);
                        stalled_tx.notify_one();
                        continue;
                    }
                    Reply::Cut => continue,
                    Reply::Late => {
                        "HTTP/1.1 408 Request Timeout\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_owned()
                    }
                    Reply::Answer => format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ANSWER}",
                        ANSWER.len()
                    ),
                };
                let _ = socket.write_all(response.as_bytes()).await;
                held.push(socket);
            }
        });
        MockEndpoint {
            endpoint: Endpoint {
                base_url: format!("http://{address}/v1"),
                auth: AuthScheme::ApiKey,
                credential: Credential::Token("key".into()),
            },
            seen,
            stalled,
        }
    }

    /// Gives up on a silent endpoint after 300 ms.
    fn quick() -> RetryPolicy {
        RetryPolicy {
            base_delay: Duration::from_millis(5),
            idle_timeout: Duration::from_millis(300),
            first_event_timeout: Duration::from_millis(300),
            unreachable_window: Duration::from_secs(20),
            ..RetryPolicy::default()
        }
    }

    /// Waits long enough for a large request to be read and answered.
    fn patient() -> RetryPolicy {
        RetryPolicy {
            idle_timeout: Duration::from_secs(60),
            first_event_timeout: Duration::from_secs(60),
            ..quick()
        }
    }

    fn with(text: &str, pictures: Vec<Content>) -> Item {
        let mut item = Item::user_text(text);
        let Item::Message(message) = &mut item else {
            unreachable!()
        };
        message.content.extend(pictures);
        item
    }

    fn with_picture(text: &str) -> Item {
        with(text, vec![image_content(20, 10, ImageFormat::Png)])
    }

    /// Five pictures of over 4 MB each, sent as they are: far more than a
    /// local connection takes in while the other end is not reading.
    fn large_pictures() -> Vec<Content> {
        static PICTURE: OnceLock<String> = OnceLock::new();
        let image_url = PICTURE.get_or_init(|| {
            let url = data_url(
                &image::DynamicImage::ImageRgb8(noise(1200, 1200)),
                ImageFormat::Png,
            );
            assert!((5_600_000..6_600_000).contains(&url.len()), "{}", url.len());
            url
        });
        vec![
            Content::InputImage {
                image_url: image_url.clone()
            };
            5
        ]
    }

    fn too_large(text: &str) -> Item {
        with(text, large_pictures())
    }

    /// The blocks of a message made from `too_large`, its pictures as `kind`.
    fn large(kind: &'static str) -> Vec<&'static str> {
        let mut blocks = vec!["text"];
        blocks.extend([kind; 5]);
        blocks
    }

    fn asking(input: Vec<Item>) -> Request {
        Request {
            input,
            ..image_request(String::new())
        }
    }

    /// The kinds of block in each message of a recorded request, a note that
    /// stands for an image as "left out".
    fn blocks(body: &Value) -> Vec<Vec<String>> {
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|message| {
                message["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|block| match block["text"].as_str() {
                        Some(text) if text == IMAGE_LEFT_OUT => "left out".to_owned(),
                        _ => block["type"].as_str().unwrap().to_owned(),
                    })
                    .collect()
            })
            .collect()
    }

    /// Streams `request` and returns the reasons of the retries on the way.
    async fn stream(
        client: &MessagesClient,
        request: &Request,
    ) -> (Result<Completion>, Vec<String>) {
        let (sink, mut events) = tokio::sync::mpsc::channel(100);
        tokio::join!(client.stream(request, sink), async {
            let mut reasons = Vec::new();
            while let Some(event) = events.recv().await {
                if let StreamEvent::Retry {
                    retry: Some(retry), ..
                } = event
                {
                    reasons.push(retry.reason);
                }
            }
            reasons
        })
    }

    /// Streams `request` against a mock whose first reply is `Reply::Silent`.
    /// Waits for the server to park the silent connection, pauses virtual time
    /// so Tokio auto-advances straight to `first_event_timeout`, and resumes
    /// real time as soon as the retry is emitted so the follow-up attempt runs
    /// without racing the clock.
    async fn stream_silent(
        client: &MessagesClient,
        request: &Request,
        stalled: &tokio::sync::Notify,
    ) -> (Result<Completion>, Vec<String>) {
        let (sink, mut events) = tokio::sync::mpsc::channel(100);
        let retry_seen = Arc::new(tokio::sync::Notify::new());
        let retry_tx = retry_seen.clone();
        let finished = Arc::new(tokio::sync::Notify::new());
        let finished_tx = finished.clone();
        let (result, reasons, ()) = tokio::join!(
            async {
                let result = client.stream(request, sink).await;
                finished_tx.notify_waiters();
                result
            },
            async {
                let mut reasons = Vec::new();
                while let Some(event) = events.recv().await {
                    if let StreamEvent::Retry {
                        retry: Some(retry), ..
                    } = event
                    {
                        reasons.push(retry.reason);
                        retry_tx.notify_one();
                    }
                }
                reasons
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
        (result, reasons)
    }

    #[test]
    fn a_body_made_again_counts_what_it_sends_from_nothing() {
        let bytes: Arc<[u8]> = vec![0_u8; 3 * Upload::PIECE].into();
        let upload = Upload {
            size: bytes.len(),
            images: 1,
            handed_over: Arc::default(),
        };
        // The first attempt went out whole before its sign-in was refused.
        upload.handed_over.store(bytes.len(), Ordering::Relaxed);
        assert!(!upload.unfinished());
        let _again = upload.body(bytes);
        assert!(upload.unfinished(), "{upload}");
    }

    #[tokio::test]
    async fn a_request_too_large_to_send_in_time_is_sent_again_without_its_images() {
        for stall in [Reply::Silent, Reply::Late] {
            let mock = endpoint(vec![stall, Reply::Answer]).await;
            let client = MessagesClient::new(mock.endpoint, patient()).unwrap();
            let request = asking(vec![too_large("Look")]);
            let (result, reasons) = match stall {
                Reply::Silent => stream_silent(&client, &request, &mock.stalled).await,
                _ => stream(&client, &request).await,
            };
            result.unwrap();
            let seen = mock.seen.lock().clone();
            assert_eq!(seen[0], Value::Null, "the first request was read whole");
            assert_eq!(blocks(&seen[1]), [large("left out")]);
            assert_eq!(reasons.len(), 1, "{reasons:?}");
            assert!(
                reasons[0].contains("MB request with 5 images")
                    && reasons[0].contains("MB of it sent")
                    && !reasons[0].contains("Tailscale"),
                "{reasons:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_slow_answer_to_a_request_that_arrived_whole_keeps_its_images() {
        for slow in [Reply::Silent, Reply::Late] {
            let mock = endpoint(vec![slow, Reply::Answer]).await;
            let client = MessagesClient::new(mock.endpoint, patient()).unwrap();
            let request = asking(vec![with_picture("Look")]);
            let (result, reasons) = match slow {
                Reply::Silent => stream_silent(&client, &request, &mock.stalled).await,
                _ => stream(&client, &request).await,
            };
            result.unwrap();
            let seen = mock.seen.lock().clone();
            assert_eq!(blocks(&seen[1]), [["text", "image"]]);
            assert_eq!(seen[0], seen[1]);
            assert!(
                reasons[0].contains("request with 1 image, all of it sent"),
                "{reasons:?}"
            );
            assert!(client.left_out.lock().is_none());
        }
    }

    #[tokio::test]
    async fn a_connection_lost_while_sending_keeps_the_images() {
        let mock = endpoint(vec![Reply::Cut, Reply::Answer]).await;
        let client = MessagesClient::new(mock.endpoint, patient()).unwrap();
        let (result, reasons) = stream(&client, &asking(vec![too_large("Look")])).await;
        result.unwrap();
        assert_eq!(reasons.len(), 1, "{reasons:?}");
        let seen = mock.seen.lock();
        assert_eq!(seen[0], Value::Null);
        assert_eq!(blocks(&seen[1]), [large("image")]);
        assert!(client.left_out.lock().is_none());
    }

    #[tokio::test]
    async fn later_requests_leave_the_same_images_out_and_send_new_ones() {
        let mock = endpoint(vec![Reply::Silent, Reply::Answer]).await;
        let client = MessagesClient::new(mock.endpoint, patient()).unwrap();
        let first = too_large("Look");
        stream_silent(&client, &asking(vec![first.clone()]), &mock.stalled)
            .await
            .0
            .unwrap();

        // The same history with a picture added since: one attempt, the old pictures still notes.
        let grown = asking(vec![
            first,
            assistant("Seen."),
            with_picture("And this one"),
        ]);
        let (result, reasons) = stream(&client, &grown).await;
        result.unwrap();
        assert!(reasons.is_empty(), "{reasons:?}");
        assert_eq!(
            blocks(&mock.seen.lock()[2]),
            [large("left out"), vec!["text"], vec!["text", "image"]]
        );

        // A history that begins differently was rewritten: its pictures are sent.
        let rewritten = asking(vec![with_picture("A summary"), with_picture("Look again")]);
        stream(&client, &rewritten).await.0.unwrap();
        assert_eq!(
            blocks(&mock.seen.lock()[3]),
            [["text", "image", "text", "image"]]
        );
    }

    #[tokio::test]
    async fn a_request_that_fails_without_its_images_too_keeps_them_next_time() {
        let replies = Arc::new(Mutex::new([Reply::Late].into()));
        let mock = serving(replies.clone()).await;
        let policy = RetryPolicy {
            unreachable_window: Duration::from_millis(700),
            ..patient()
        };
        let client = MessagesClient::new(mock.endpoint, policy).unwrap();
        let request = asking(vec![too_large("Look")]);
        let (result, _) = stream(&client, &request).await;
        assert!(result.is_err());
        let attempts = mock.seen.lock().len();
        assert!(attempts >= 2, "{attempts} attempts");
        assert_eq!(blocks(&mock.seen.lock()[1]), [large("left out")]);

        // The endpoint answers again: nothing was learnt about the pictures, so they are sent.
        *replies.lock() = [Reply::Answer].into();
        stream(&client, &request).await.0.unwrap();
        assert_eq!(blocks(mock.seen.lock().last().unwrap()), [large("image")]);
    }

    #[tokio::test]
    async fn a_picture_that_moved_into_the_start_of_a_rewritten_history_is_sent() {
        let mock = endpoint(vec![Reply::Silent, Reply::Answer]).await;
        let client = MessagesClient::new(mock.endpoint, patient()).unwrap();
        let first = Item::user_text("First");
        let history = asking(vec![first.clone(), assistant("Seen."), too_large("Look")]);
        stream_silent(&client, &history, &mock.stalled)
            .await
            .0
            .unwrap();
        assert_eq!(
            blocks(&mock.seen.lock()[1]),
            [vec!["text"], vec!["text"], large("left out")]
        );

        // The history was rewritten in place: it begins with the same message and is no
        // shorter, and a new picture now sits where the old cutoff reached.
        let rewritten = asking(vec![
            first,
            with_picture("A new one"),
            assistant("Seen."),
            Item::user_text("Go on"),
        ]);
        stream(&client, &rewritten).await.0.unwrap();
        assert_eq!(
            blocks(&mock.seen.lock()[2]),
            [vec!["text", "text", "image"], vec!["text"], vec!["text"]]
        );
    }

    #[tokio::test]
    async fn a_picture_replaced_by_one_of_the_same_size_is_sent() {
        let mock = endpoint(vec![Reply::Late, Reply::Answer]).await;
        let client = MessagesClient::new(mock.endpoint, patient()).unwrap();
        // The same words and large pictures, with one small picture of another colour.
        let coloured = |colour: [u8; 3]| {
            let image = image::RgbImage::from_pixel(20, 10, image::Rgb(colour));
            let mut pictures = vec![Content::InputImage {
                image_url: data_url(&image::DynamicImage::ImageRgb8(image), ImageFormat::Png),
            }];
            pictures.extend(large_pictures());
            with("Look", pictures)
        };
        let (red, blue) = (coloured([200, 0, 0]), coloured([0, 0, 200]));
        let size = |item: &Item| serde_json::to_string(item).unwrap().len();
        assert_eq!(
            size(&red),
            size(&blue),
            "the two messages must be the same size"
        );
        assert_ne!(red, blue);
        stream(&client, &asking(vec![red])).await.0.unwrap();

        stream(&client, &asking(vec![blue])).await.0.unwrap();
        let mut whole = vec!["text"];
        whole.extend(["image"; 6]);
        assert_eq!(blocks(&mock.seen.lock()[2]), [whole]);
    }

    #[tokio::test]
    async fn a_tool_result_that_arrives_later_does_not_bring_the_images_back() {
        let mock = endpoint(vec![Reply::Silent, Reply::Answer]).await;
        let client = MessagesClient::new(mock.endpoint, patient()).unwrap();
        let waiting = asking(vec![
            too_large("Look"),
            call("c1"),
            output("c1", RUNNING_PLACEHOLDER),
        ]);
        stream_silent(&client, &waiting, &mock.stalled)
            .await
            .0
            .unwrap();

        // The same history once the call has answered, at another length than its placeholder.
        let answered = asking(vec![
            too_large("Look"),
            call("c1"),
            output(
                "c1",
                "a result much longer than the placeholder it replaces, line after line",
            ),
            Item::user_text("Go on"),
        ]);
        let (result, reasons) = stream(&client, &answered).await;
        result.unwrap();
        assert!(reasons.is_empty(), "{reasons:?}");
        assert_eq!(blocks(&mock.seen.lock()[2])[0], large("left out"));
    }

    #[tokio::test]
    async fn a_stalled_request_without_images_is_sent_again_as_it_is() {
        let mock = endpoint(vec![Reply::Silent, Reply::Answer]).await;
        let client = MessagesClient::new(mock.endpoint, patient()).unwrap();
        let request = asking(vec![Item::user_text("Look")]);
        stream_silent(&client, &request, &mock.stalled)
            .await
            .0
            .unwrap();
        let seen = mock.seen.lock().clone();
        assert_eq!(seen[0], seen[1]);
        assert!(client.left_out.lock().is_none());
    }

    #[tokio::test]
    async fn an_endpoint_that_refuses_connections_keeps_the_images() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let endpoint = Endpoint {
            base_url: format!("http://{address}/v1"),
            auth: AuthScheme::ApiKey,
            credential: Credential::Token("key".into()),
        };
        let policy = RetryPolicy {
            // Windows loopback SYN-refusal takes ~1-2s per connect attempt;
            // allow enough header/idle wait so refused connections fail as
            // connection errors rather than response-header timeouts.
            idle_timeout: if cfg!(windows) {
                Duration::from_secs(10)
            } else {
                quick().idle_timeout
            },
            first_event_timeout: if cfg!(windows) {
                Duration::from_secs(10)
            } else {
                quick().first_event_timeout
            },
            first_byte_timeout: if cfg!(windows) {
                Duration::from_secs(10)
            } else {
                quick().first_byte_timeout
            },
            unreachable_window: Duration::from_millis(100),
            ..quick()
        };
        let client = MessagesClient::new(endpoint, policy).unwrap();
        let (result, reasons) = stream(&client, &asking(vec![with_picture("Look")])).await;
        assert!(result.is_err());
        assert!(
            reasons.iter().all(|reason| !reason.contains("MB request")),
            "{reasons:?}"
        );
        assert!(client.left_out.lock().is_none());
    }

    #[tokio::test]
    async fn a_non_retryable_408_during_an_unfinished_upload_still_retries_without_images() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        tokio::spawn(async move {
            let mut held = Vec::new();
            for attempt in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = [0_u8; 64 * 1024];
                let mut request = Vec::new();
                let (head, length) = loop {
                    let count = socket.read(&mut buffer).await.unwrap();
                    assert!(count > 0);
                    request.extend_from_slice(&buffer[..count]);
                    let Some(head) = request.windows(4).position(|part| part == b"\r\n\r\n") else {
                        continue;
                    };
                    let length: usize = String::from_utf8_lossy(&request[..head])
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|value| value.trim().parse().unwrap())
                        })
                        .unwrap();
                    break (head + 4, length);
                };
                if attempt == 0 {
                    record.lock().push(Value::Null);
                    let body = r#"{"error":{"code":"rejected","message":"the model service rejected the request","retryable":false,"retry_after_seconds":null}}"#;
                    let response = format!(
                        "HTTP/1.1 408 Request Timeout\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    held.push(socket);
                } else {
                    while request.len() < head + length {
                        let count = socket.read(&mut buffer).await.unwrap();
                        assert!(count > 0);
                        request.extend_from_slice(&buffer[..count]);
                    }
                    let body = serde_json::from_slice(&request[head..head + length]).unwrap();
                    record.lock().push(body);
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ANSWER}",
                        ANSWER.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    held.push(socket);
                }
            }
        });
        let endpoint = Endpoint {
            base_url: format!("http://{address}/v1"),
            auth: AuthScheme::ApiKey,
            credential: Credential::Token("key".into()),
        };
        let client = MessagesClient::new(endpoint, patient()).unwrap();
        let (result, reasons) = stream(&client, &asking(vec![too_large("Look")])).await;
        result.unwrap();
        let seen = seen.lock().clone();
        assert_eq!(seen[0], Value::Null);
        assert_eq!(blocks(&seen[1]), [large("left out")]);
        assert_eq!(reasons.len(), 1, "{reasons:?}");
    }
}
