use std::{collections::HashSet, time::SystemTime};

use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::{
    context::{Durable, RUNNING_PLACEHOLDER},
    coordinator::prompt_hashes,
    item::{Content, FunctionCall, Item, Message, ReasoningSource, Role},
    responses::{
        Request, ResponsesClient, Routing, StreamEvent, Usage, is_visible_added, is_visible_done,
        starts_item,
    },
};

pub const CLEAR_ABOVE_CHARS: usize = 500;
pub const PROTECTED_RECENT_OUTPUTS: usize = 2;
/// Most a compacted head may hold. It is re-sent on every later model call, so
/// it is bounded on its own rather than by the context window.
pub const MAX_HEAD_TOKENS: u64 = 100_000;
pub const TRIM_NOTICE: &str = "Earlier tool calls, tool outputs, reasoning, and images were removed to fit the context window; the messages below are the surviving user and assistant text from those turns.";
pub const DROP_NOTICE: &str = "Conversation before this point was dropped to fit the context window. Re-read files and re-run commands rather than assuming their earlier state.";
pub const SUMMARY_PROMPT: &str = "The conversation above is being compacted. Write a summary with exactly these sections, each a heading followed by terse bullets. Preserve exact file paths, identifiers, commands, and error text; do not paraphrase them.\n\n## Task\nWhat the user asked for and the constraints given.\n\n## Decisions\nChoices made and why, including rejected alternatives.\n\n## Files and code\nEvery file read or changed, with what changed in each.\n\n## Commands and results\nCommands run and what they returned that matters.\n\n## Open questions\nAnything unresolved or awaiting the user.\n\n## Next steps\nWhat remains, in order.\n\nReply with the summary only.";

#[derive(Clone, Copy, Debug)]
pub struct Budget {
    pub window: u64,
    pub threshold: f64,
    pub reserved_output_tokens: u64,
    pub keep_tokens: u64,
    pub keep_messages: usize,
    /// Optional ceiling on `trigger()` (e.g. for persistent threads on large
    /// context windows). `None` or `Some(0)` disables the cap.
    pub max_trigger_tokens: Option<u64>,
}

impl Budget {
    fn window_trigger(&self) -> u64 {
        ((self.window as f64 * self.threshold) as u64).saturating_sub(self.reserved_output_tokens)
    }

    /// Usage at which compaction runs: the threshold share of the window minus
    /// room for the model's reply, capped by `max_trigger_tokens` when set.
    /// A positive cap is kept strictly above `keep_tokens` so compaction
    /// leaves room for the retained tail, while never raising the trigger
    /// above the window-based threshold.
    pub fn trigger(&self) -> u64 {
        let window_trigger = self.window_trigger();
        match self.max_trigger_tokens.filter(|&max| max > 0) {
            Some(max) => window_trigger.min(max.max(self.keep_tokens.saturating_add(1))),
            None => window_trigger,
        }
    }

    /// Effective context span used for proportional compaction heuristics
    /// (stuck-head backoff and small-head local bypass): the real window, or
    /// the capped trigger span when `max_trigger_tokens` lowers the trigger.
    fn effective_span(&self) -> u64 {
        let window_trigger = self.window_trigger();
        let trigger = self.trigger();
        if trigger < window_trigger {
            trigger.saturating_add(self.reserved_output_tokens)
        } else {
            self.window
        }
    }

    /// Size the compacted history should fit in before a model call is worth it.
    pub fn target(&self) -> u64 {
        self.trigger() / 2
    }
}

/// Estimates text at four serialized bytes per token and charges a fixed 4,096
/// tokens per input image. Native replay payloads take precedence.
pub fn estimate_tokens(item: &Item) -> u64 {
    if let Item::Message(message) = item
        && message.native_step.is_none()
    {
        let images = message
            .content
            .iter()
            .filter(|part| matches!(part, Content::InputImage { .. }))
            .count() as u64;
        if images > 0 {
            let text = Message {
                kind: message.kind,
                role: message.role,
                content: message
                    .content
                    .iter()
                    .filter(|part| !matches!(part, Content::InputImage { .. }))
                    .cloned()
                    .collect(),
                phase: message.phase.clone(),
                native_step: None,
                id: message.id.clone(),
            };
            return estimate_tokens(&Item::Message(text)) + images * 4_096;
        }
    }
    let native = match item {
        Item::Message(message) => message.native_step.as_ref(),
        Item::Reasoning(reasoning) => reasoning.native_step.as_ref(),
        Item::FunctionCall(call) => call.native_step.as_ref(),
        _ => None,
    };
    native
        .map(serde_json::to_string)
        .unwrap_or_else(|| serde_json::to_string(item))
        .map(|text| text.len() as u64)
        .unwrap_or(0)
        .div_ceil(4)
}

pub fn estimate_total(items: &[Item]) -> u64 {
    items.iter().map(estimate_tokens).sum()
}

/// What the last completed model call reported, and the serialized estimate
/// of what that report covers: the request plus the completion's own items.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Calibration {
    /// The provider's `total_tokens` for that call.
    pub total_tokens: u64,
    /// `estimate_total` of the request and its completion when it finished.
    pub estimate: u64,
    /// `Routing::reasoning_included` of that call's response.
    pub reasoning_included: Option<bool>,
}

/// Tokens the next request holds, counted as Codex counts them: the
/// provider's last total, plus whatever changed since that call, plus past
/// encrypted reasoning unless the provider said its total already includes
/// it. `estimated` is the serialized estimate of the next request; the
/// change since the call is how far it grew past `Calibration::estimate`,
/// so late user input, replaced tool results and a new workspace prompt all
/// count. Without a provider total since the history was last rewritten,
/// `estimated` stands alone.
pub fn context_tokens(history: &[Item], estimated: u64, calibration: Option<Calibration>) -> u64 {
    let Some(calibration) = calibration.filter(|calibration| calibration.total_tokens > 0) else {
        return estimated;
    };
    let reasoning = if calibration.reasoning_included == Some(true) {
        0
    } else {
        past_reasoning_tokens(history)
    };
    calibration.total_tokens + reasoning + estimated.saturating_sub(calibration.estimate)
}

/// Encrypted reasoning before the latest user message, which the provider
/// leaves out of its usage unless it sends `x-reasoning-included`.
pub fn past_reasoning_tokens(history: &[Item]) -> u64 {
    let Some(last_user) = history.iter().rposition(
        |item| matches!(item, Item::Message(message) if matches!(message.role, Role::User)),
    ) else {
        return 0;
    };
    history[..last_user]
        .iter()
        .filter_map(|item| match item {
            Item::Reasoning(reasoning) => reasoning.encrypted_content.as_ref(),
            _ => None,
        })
        .map(|content| reasoning_tokens(content.len()))
        .sum()
}

/// Codex's estimate of the reasoning an encrypted blob of `encoded_len`
/// bytes carries: three quarters of it, less 650 bytes of envelope, at four
/// bytes per token (openai/codex@360319d8 `core/src/context_manager/history.rs:1058`,
/// `utils/string/src/truncate.rs:96`).
pub fn reasoning_tokens(encoded_len: usize) -> u64 {
    ((encoded_len as u64 * 3 / 4).saturating_sub(650)).div_ceil(4)
}

/// Index where the preserved tail begins. The tail is the shortest run of
/// recent items holding at least `keep_tokens` and `keep_messages` user or
/// assistant text messages, widened back to the start of a user turn so tool
/// calls stay with their outputs. At least one full turn stays ahead of it to
/// compact; a single-turn history compacts entirely.
pub fn tail_start(history: &[Item], budget: &Budget) -> usize {
    let mut tokens = 0;
    let mut messages = 0;
    let mut start = history.len();
    for (index, item) in history.iter().enumerate().rev() {
        if tokens >= budget.keep_tokens && messages >= budget.keep_messages {
            break;
        }
        tokens += estimate_tokens(item);
        if is_text_message(item) {
            messages += 1;
        }
        start = index;
    }
    let turn_starts: Vec<usize> = history
        .iter()
        .enumerate()
        .filter(|(_, item)| is_user_message(item))
        .map(|(index, _)| index)
        .collect();
    let aligned = turn_starts
        .iter()
        .rev()
        .find(|&&turn| turn <= start)
        .copied()
        .unwrap_or(0);
    if aligned > 0 {
        return aligned;
    }
    match turn_starts.get(1) {
        Some(&second) => second,
        None => history.len(),
    }
}

pub const NOT_YET_AVAILABLE: &str = "[result not yet available when this history was compacted]";

/// Moves each tool result that arrived after a compaction into the
/// `NOT_YET_AVAILABLE` placeholder it answers, so every call keeps one output.
pub fn fill_placeholders(history: &mut Vec<Item>) {
    replace_placeholders(history, &[NOT_YET_AVAILABLE]);
}

/// `fill_placeholders`, and a result that arrived after the model saw its
/// call as still running also takes that placeholder's slot. A running
/// placeholder with no result yet is dropped: the coordinator gives a call
/// that still runs a new one at the end, and the compaction snapshot never
/// describes a call as running to a reader that cannot deliver its result.
/// Only for a history compaction is rewriting anyway: elsewhere the
/// placeholder stays, because the provider already cached it.
pub fn settle_placeholders(history: &mut Vec<Item>) {
    replace_placeholders(history, &[NOT_YET_AVAILABLE, RUNNING_PLACEHOLDER]);
    history.retain(|item| {
        !matches!(item, Item::FunctionCallOutput(output) if output.output == RUNNING_PLACEHOLDER)
    });
}

fn replace_placeholders(history: &mut Vec<Item>, placeholders: &[&str]) {
    let mut index = 0;
    while index < history.len() {
        let placeholder = match &history[index] {
            Item::FunctionCallOutput(output) if !placeholders.contains(&output.output.as_str()) => {
                history[..index].iter().position(|earlier| {
                    matches!(earlier, Item::FunctionCallOutput(earlier)
                        if earlier.call_id == output.call_id
                            && placeholders.contains(&earlier.output.as_str()))
                })
            }
            _ => None,
        };
        match placeholder {
            Some(position) => history[position] = history.remove(index),
            None => index += 1,
        }
    }
}

/// Gives every call in `head` whose output is in neither `head` nor `tail` a
/// placeholder output, so the head is a valid request on its own. When the
/// real result lands it replaces the placeholder if the call is still in the
/// context, or arrives as text if the call was summarized away.
pub fn answer_open_calls(head: &mut Vec<Item>, tail: &[Item]) -> usize {
    let answered: HashSet<String> = head
        .iter()
        .chain(tail)
        .filter_map(|item| match item {
            Item::FunctionCallOutput(output) => Some(output.call_id.clone()),
            _ => None,
        })
        .collect();
    let open: Vec<String> = head
        .iter()
        .filter_map(|item| match item {
            Item::FunctionCall(call) if !answered.contains(&call.call_id) => {
                Some(call.call_id.clone())
            }
            _ => None,
        })
        .collect();
    for call_id in &open {
        head.push(Item::function_call_output(call_id, NOT_YET_AVAILABLE));
    }
    open.len()
}

pub const INTERRUPTED: &str =
    "Tool call was interrupted before it produced output; re-run it if the result is needed.";

/// Calls the model last saw as still running that no longer run, such as
/// those a restart interrupted. Their result belongs after the placeholder,
/// which stays in place so the cached prefix survives.
pub fn orphaned_placeholders(items: &[Item], pending: &HashSet<String>) -> Vec<String> {
    let mut placeholders = Vec::new();
    let mut answered = HashSet::new();
    for item in items {
        if let Item::FunctionCallOutput(output) = item {
            if output.output == RUNNING_PLACEHOLDER {
                placeholders.push(output.call_id.as_str());
            } else {
                answered.insert(output.call_id.as_str());
            }
        }
    }
    placeholders
        .into_iter()
        .filter(|id| !answered.contains(id) && !pending.contains(*id))
        .map(str::to_owned)
        .collect()
}

/// Makes a history acceptable to the API: an output whose call is gone becomes
/// a developer note carrying its text, and a call whose output never arrived
/// and is not still `pending` gets one saying so. Returns how many items were
/// repaired.
pub fn repair(items: &mut Vec<Item>, pending: &HashSet<String>) -> usize {
    let calls: HashSet<String> = items
        .iter()
        .filter_map(|item| match item {
            Item::FunctionCall(call) => Some(call.call_id.clone()),
            _ => None,
        })
        .collect();
    let answered: HashSet<String> = items
        .iter()
        .filter_map(|item| match item {
            Item::FunctionCallOutput(output) if calls.contains(&output.call_id) => {
                Some(output.call_id.clone())
            }
            _ => None,
        })
        .collect();
    let mut repaired = 0;
    let mut fixed = Vec::with_capacity(items.len() + calls.len());
    for item in items.drain(..) {
        match item {
            Item::FunctionCallOutput(output) if !calls.contains(&output.call_id) => {
                repaired += 1;
                fixed.push(Item::developer_text(format!(
                    "Result of tool call {}, whose call was compacted out of the context:\n{}",
                    output.call_id, output.output
                )));
            }
            Item::FunctionCall(call)
                if !answered.contains(&call.call_id) && !pending.contains(&call.call_id) =>
            {
                repaired += 1;
                let id = call.call_id.clone();
                fixed.push(Item::FunctionCall(call));
                fixed.push(Item::function_call_output(id, INTERRUPTED));
            }
            other => fixed.push(other),
        }
    }
    *items = fixed;
    repaired
}

/// First layer: keep signed steps intact and drop other reasoning.
/// Tool outputs and unsigned call arguments over `CLEAR_ABOVE_CHARS` become
/// placeholders, images become a note. The last `protect_recent` tool outputs
/// stay verbatim, for the mid-turn case where the head is the turn in
/// progress and the model has not read them yet. Nothing is rephrased.
pub fn clear_tools(head: &[Item], protect_recent: usize) -> Vec<Item> {
    clear_tools_inner(head, protect_recent, false)
}

fn clear_tools_inner(head: &[Item], protect_recent: usize, keep_workspace: bool) -> Vec<Item> {
    let protected_from = protect_recent
        .checked_sub(1)
        .and_then(|nth| {
            head.iter()
                .enumerate()
                .rev()
                .filter(|(_, item)| matches!(item, Item::FunctionCallOutput(_)))
                .nth(nth)
                .map(|(index, _)| index)
        })
        .unwrap_or(head.len());
    // A Chat signature covers the assistant's whole batch of calls, even
    // if text intervenes. Never clear one of its arguments independently.
    let mut signed = false;
    head.iter()
        .map(|item| {
            signed = signed_after(item, signed);
            (item, signed)
        })
        .enumerate()
        .filter_map(|(index, (item, signed))| match item {
            Item::Reasoning(reasoning) if reasoning.source() != ReasoningSource::Gemini && !signed => None,
            Item::FunctionCallOutput(output)
                if output.output.len() > CLEAR_ABOVE_CHARS && index < protected_from =>
            {
                Some(Item::tool_output(
                    output.call_id.clone(),
                    format!(
                        "[tool output cleared during compaction: {} chars. Re-run the call if the content is needed.]",
                        output.output.len()
                    ),
                    output.is_error,
                ))
            }
            Item::FunctionCall(call) if !signed && call.arguments.len() > CLEAR_ABOVE_CHARS && !call.id.as_deref().is_some_and(|id| id.starts_with(crate::interactions::ITEM_PREFIX)) => {
                Some(Item::FunctionCall(FunctionCall {
                    kind: call.kind,
                    call_id: call.call_id.clone(),
                    name: call.name.clone(),
                    arguments: json!({
                        "cleared": format!("{} chars of arguments removed during compaction", call.arguments.len())
                    })
                    .to_string(),
                    id: call.id.clone(),
                    native_step: None,
                }))
            }
            Item::Message(message) if message.native_step.is_some() => Some(item.clone()),
            Item::Message(_)
                if Durable::is_copy(item)
                    && !(keep_workspace && Durable::Workspace.body(item).is_some()) =>
            {
                None
            }
            Item::Message(message) => Some(Item::Message(without_images(message))),
            other => Some(other.clone()),
        })
        .collect()
}

/// Last layer: user and assistant text only, with a note saying so.
pub fn trim(head: &[Item]) -> Vec<Item> {
    let mut kept: Vec<Item> = head
        .iter()
        .filter_map(|item| match item {
            Item::Message(message) if matches!(message.role, Role::User | Role::Assistant) => {
                let message = without_images(message);
                (!message.content.is_empty()).then_some(Item::Message(message))
            }
            _ => None,
        })
        .collect();
    kept.insert(0, Item::developer_text(TRIM_NOTICE));
    kept
}

/// Drops whole turns from the front until the estimate fits `max_tokens`,
/// leaving a note in place of what was dropped. When one turn is left and
/// it alone is over, as in a long-running turn of tool calls, its oldest
/// items after the message that opened it go next, so the turn keeps its
/// request and its newest work. An output whose call was dropped (a steer
/// can put a user message between the two) is dropped as well, so what
/// remains stays a valid request.
pub fn bound(items: Vec<Item>, max_tokens: u64) -> Vec<Item> {
    let mut sized: Vec<(Item, u64)> = items
        .into_iter()
        .map(|item| {
            let tokens = estimate_tokens(&item);
            (item, tokens)
        })
        .collect();
    let mut dropped_turns = false;
    let mut dropped_within = false;
    loop {
        let total: u64 = sized.iter().map(|(_, tokens)| tokens).sum();
        if total <= max_tokens {
            break;
        }
        let mut turns = sized
            .iter()
            .enumerate()
            .filter(|(_, (item, _))| is_user_message(item))
            .map(|(index, _)| index);
        let range = match (turns.next(), turns.next()) {
            (Some(first), Some(second)) => {
                dropped_turns = true;
                first..second
            }
            (opening, None) => {
                let start = opening.map_or(0, |first| first + 1);
                let Some(stop) = turn_cut(&sized, start, total, max_tokens) else {
                    break;
                };
                dropped_within = true;
                start..stop
            }
            (None, Some(_)) => unreachable!("a second turn implies a first"),
        };
        sized.drain(range);
        let calls: HashSet<String> = sized
            .iter()
            .filter_map(|(item, _)| match item {
                Item::FunctionCall(call) => Some(call.call_id.clone()),
                _ => None,
            })
            .collect();
        sized.retain(|(item, _)| match item {
            Item::FunctionCallOutput(output) => calls.contains(&output.call_id),
            _ => true,
        });
    }
    let mut items: Vec<Item> = sized.into_iter().map(|(item, _)| item).collect();
    let opening = items.iter().position(is_user_message);
    if dropped_within {
        insert_drop_notice(&mut items, opening.map_or(0, |first| first + 1));
    }
    if dropped_turns {
        insert_drop_notice(&mut items, opening.unwrap_or(0));
    }
    items
}

/// Whether a Chat reasoning signature covers `item`, given whether it covered
/// the item before: a signed reasoning step opens a batch, and the calls and
/// assistant text after it stay in that batch until anything else comes.
fn signed_after(item: &Item, signed: bool) -> bool {
    match item {
        Item::Reasoning(reasoning) => reasoning
            .native_step
            .as_ref()
            .is_some_and(|step| step["reasoning_details"].is_array()),
        Item::FunctionCall(_) => signed,
        Item::Message(message) if message.role == Role::Assistant => signed,
        _ => false,
    }
}

/// Where the newest work of a turn begins, which a cut keeps whole: the last
/// item, back to the call a trailing output answers, and back over the rest
/// of that model response to the reasoning that opened it. Never before
/// `start`.
fn newest_work(sized: &[(Item, u64)], start: usize) -> Option<usize> {
    let mut from = sized.len().checked_sub(1).filter(|&last| last >= start)?;
    if let Item::FunctionCallOutput(output) = &sized[from].0
        && let Some(call) = sized[start..from].iter().position(
            |(item, _)| matches!(item, Item::FunctionCall(call) if call.call_id == output.call_id),
        )
    {
        from = start + call;
    }
    let in_response = |item: &Item| {
        matches!(item, Item::FunctionCall(_))
            || matches!(item, Item::Message(message) if message.role == Role::Assistant)
    };
    while from > start && in_response(&sized[from].0) {
        match &sized[from - 1].0 {
            Item::Reasoning(_) => {
                from -= 1;
                break;
            }
            previous if in_response(previous) => from -= 1,
            _ => break,
        }
    }
    Some(from)
}

/// Where to cut the one turn left so it fits `max_tokens`: `start..stop`, its
/// oldest work after the opening, goes. The newest work stays whole, and a
/// cut never splits a signed batch (see `signed_after`), whose calls the
/// provider refuses without the signature that came ahead of them. `None`
/// when no cut both fits and keeps the newest work, as when the opening
/// message alone is over: the turn is left whole rather than emptied, so a
/// model summary still sees it.
fn turn_cut(sized: &[(Item, u64)], start: usize, total: u64, max_tokens: u64) -> Option<usize> {
    let newest = newest_work(sized, start)?;
    let kept: u64 = sized[..start]
        .iter()
        .chain(&sized[newest..])
        .map(|(_, tokens)| tokens)
        .sum();
    if kept > max_tokens {
        return None;
    }
    // Whether `item` belongs to the signed batch before it.
    let continues = |item: &Item, signed: bool| {
        signed && !matches!(item, Item::Reasoning(_)) && signed_after(item, signed)
    };
    let excess = total - max_tokens;
    let mut freed = 0;
    let mut signed = false;
    let mut stop = start;
    while stop < newest && (freed < excess || continues(&sized[stop].0, signed)) {
        signed = signed_after(&sized[stop].0, signed);
        freed += sized[stop].1;
        stop += 1;
    }
    let splits_batch = sized
        .get(stop)
        .is_some_and(|(item, _)| continues(item, signed));
    (stop > start && !splits_batch).then_some(stop)
}

/// Puts `DROP_NOTICE` at `index` unless the item just before already is one,
/// so repeated compactions leave a single note rather than a stack of them.
fn insert_drop_notice(items: &mut Vec<Item>, index: usize) {
    let notice = Item::developer_text(DROP_NOTICE);
    let already = index
        .checked_sub(1)
        .and_then(|before| items.get(before))
        .is_some_and(|before| before == &notice);
    if !already {
        items.insert(index, notice);
    }
}

/// Bounds a cleared head to `MAX_HEAD_TOKENS`. Turns in the newest half of the
/// budget keep their cleared tool activity; older turns keep only user and
/// assistant text, and the oldest of those are dropped until the head fits;
/// a last turn still over the cap loses its oldest items (see `bound`).
pub fn cap(cleared: Vec<Item>) -> Vec<Item> {
    if estimate_total(&cleared) <= MAX_HEAD_TOKENS {
        return cleared;
    }
    let mut recent_tokens = 0;
    let mut recent_start = cleared.len();
    for (index, item) in cleared.iter().enumerate().rev() {
        recent_tokens += estimate_tokens(item);
        if recent_tokens > MAX_HEAD_TOKENS / 2 {
            break;
        }
        recent_start = index;
    }
    let Some(turn) = cleared[recent_start..]
        .iter()
        .position(is_user_message)
        .map(|offset| recent_start + offset)
        .filter(|&turn| turn > 0)
    else {
        return bound(cleared, MAX_HEAD_TOKENS);
    };
    let mut capped = trim(&cleared[..turn]);
    capped.extend_from_slice(&cleared[turn..]);
    bound(capped, MAX_HEAD_TOKENS)
}

/// How to compact `originals[..split]`, decided without I/O so the
/// coordinator only has to carry it out.
#[derive(Debug)]
pub struct Plan {
    pub split: usize,
    pub head_tokens: u64,
    pub summary: Summary,
}

#[derive(Debug)]
pub enum Summary {
    /// Clearing tool activity was enough; no model call.
    Local(Vec<Item>),
    /// Ask the model to summarize `input`; use `fallback` if that fails.
    Model {
        input: Vec<Item>,
        fallback: Vec<Item>,
    },
}

/// Plans a compaction of everything before the preserved tail that the model
/// has already seen (`sent` items). When the tail alone is over the target,
/// as in one long turn of tool calls, the split moves into that turn so its
/// older tool activity is compacted too. `stuck_head_tokens` is the head size
/// of the previous pass when that pass could not get under the trigger; a
/// new pass is skipped until the head has grown by a tenth of the window.
pub fn plan(
    originals: &[Item],
    sent: usize,
    budget: &Budget,
    stuck_head_tokens: Option<u64>,
) -> Option<Plan> {
    plan_with_request(originals, sent, budget, stuck_head_tokens, false)
}

/// Plans an explicit request without the automatic usage threshold. Small text
/// histories stay unchanged; eligible tool bulk is cleared before summarizing.
pub fn requested_plan(originals: &[Item], sent: usize, budget: &Budget) -> Option<Plan> {
    let budget = Budget {
        window: if budget.window == 0 {
            u64::MAX
        } else {
            budget.window
        },
        threshold: if budget.threshold <= 0.0 {
            0.8
        } else {
            budget.threshold
        },
        ..*budget
    };
    plan_with_request(originals, sent, &budget, None, true)
}

fn plan_with_request(
    originals: &[Item],
    sent: usize,
    budget: &Budget,
    stuck_head_tokens: Option<u64>,
    requested: bool,
) -> Option<Plan> {
    let mut split = tail_start(originals, budget).min(sent);
    let mid_turn = estimate_total(&originals[split..]) > budget.target();
    if mid_turn {
        split = sent;
    }
    if split == 0 {
        return None;
    }
    let (head, tail) = originals.split_at(split);
    let head_tokens = estimate_total(head);
    if requested && head_tokens < 1024 {
        return None;
    }
    if stuck_head_tokens
        .is_some_and(|previous| head_tokens < previous + budget.effective_span() / 10)
    {
        return None;
    }
    let mut head = head.to_vec();
    answer_open_calls(&mut head, tail);
    let protect = if tail.is_empty() || mid_turn {
        PROTECTED_RECENT_OUTPUTS
    } else {
        0
    };
    let mut cleared = cap(bound(clear_tools(&head, protect), budget.trigger()));
    let answered_in_tail: HashSet<String> = tail
        .iter()
        .filter_map(|item| match item {
            Item::FunctionCallOutput(output) => Some(output.call_id.clone()),
            _ => None,
        })
        .collect();
    repair(&mut cleared, &answered_in_tail);
    let tail_tokens = estimate_total(tail);
    let head_non_durable_tokens: u64 = head
        .iter()
        .filter(|item| !Durable::is_copy(item))
        .map(estimate_tokens)
        .sum();
    let cleared_tokens = estimate_total(&cleared);
    let fits_target = cleared_tokens + tail_tokens <= budget.target();
    let local = if requested {
        fits_target && cleared_tokens < head_non_durable_tokens
    } else {
        fits_target || cleared_tokens < budget.effective_span() / 10
    };
    let summary = if local {
        Summary::Local(cleared)
    } else {
        let fallback = if tail.is_empty() {
            cleared.clone()
        } else {
            bound(trim(&head), budget.target().saturating_sub(tail_tokens))
        };
        // Keep `Durable::Workspace` in the model-summarization request so its
        // leading Turn-1 prefix stays byte-identical to earlier cached turns,
        // while still clearing superseded instructions, memories, and
        // scratchpad copies; fallback and snapshots carry no durable copies.
        let mut input = cap(bound(
            clear_tools_inner(&head, protect, true),
            budget.trigger(),
        ));
        repair(&mut input, &HashSet::new());
        Summary::Model { input, fallback }
    };
    Some(Plan {
        split,
        head_tokens,
        summary,
    })
}

/// The model call a compaction made, recorded like the thread's own calls.
#[derive(Clone, Debug, PartialEq)]
pub struct SummaryCall {
    pub response_id: String,
    pub requested_at: SystemTime,
    /// When the winning HTTP attempt was sent, excluding retry backoff.
    pub attempt_requested_at: Option<SystemTime>,
    /// The provider's first stream event of the attempt that completed.
    pub started_at: Option<SystemTime>,
    pub first_item_at: Option<SystemTime>,
    pub first_visible_at: Option<SystemTime>,
    pub completed_at: SystemTime,
    /// Number of attempts made before this call succeeded (`>= 1`).
    pub attempts: u32,
    pub usage: Usage,
    pub routing: Option<Routing>,
    pub request_hash: String,
    pub prefix_hash: Option<String>,
}

/// A completed summary call. The provider answered and billed it even when
/// its text is unusable, so the call is recorded either way. If the first
/// attempt unexpectedly emitted tool calls (under a dialect that preserves
/// `tool_choice: "auto"` to keep the cached prefix) and a fallback retry with
/// forced `"none"` ran, `prior_calls` holds the earlier billed attempt.
#[derive(Debug)]
pub struct Summarized {
    pub call: SummaryCall,
    pub prior_calls: Vec<SummaryCall>,
    pub summary: Result<Vec<Item>>,
}

/// What a compaction summarizes, and the thread request it extends.
pub struct Summarize<'a> {
    pub model: &'a str,
    pub instructions: &'a str,
    pub tools: &'a [Value],
    pub scratchpad: &'a str,
    pub input: &'a [Item],
    /// The thread's cache routing key.
    pub thread: Option<&'a str>,
    /// Item count of the session's previous request, for
    /// `SummaryCall::prefix_hash`.
    pub previous_items: Option<usize>,
    /// The thread's hosted web search, sent so the cached prefix matches.
    pub web_search: Option<&'a crate::HostedSearch>,
}

/// Summarizes `input` with an ordinary model request, the same way for every
/// provider, so the result is readable text that any model can continue from.
/// The request carries the thread's `tools` and cache key so its prefix is
/// the one the thread's calls already cached; dialects that keep
/// `tool_choice: "auto"` for prefix stability retry once with forced `"none"`
/// if the model emits tool calls instead of a plain summary.
pub async fn summarize(client: &dyn ResponsesClient, args: Summarize<'_>) -> Result<Summarized> {
    let mut calls = Vec::new();
    let summary = summarize_reporting(client, args, |call| calls.push(call)).await;
    let Some(call) = calls.pop() else {
        return Err(summary.expect_err("no completed call requires an error"));
    };
    Ok(Summarized {
        call,
        prior_calls: calls,
        summary,
    })
}

/// Same as [`summarize`], but invokes `record_call` synchronously as soon as
/// each billed provider attempt finishes — before starting any cancellable
/// fallback retry — so callers that enforce a timeout or cancel the future
/// never lose accounting for an already-completed attempt.
pub async fn summarize_reporting(
    client: &dyn ResponsesClient,
    Summarize {
        model,
        instructions,
        tools,
        scratchpad,
        input,
        thread,
        previous_items,
        web_search,
    }: Summarize<'_>,
    mut record_call: impl FnMut(SummaryCall),
) -> Result<Vec<Item>> {
    let mut items = input.to_vec();
    items.push(Item::user_text(summary_prompt(scratchpad)));
    let mut request = Request {
        model: model.to_owned(),
        instructions: instructions.to_owned(),
        input: items,
        tools: tools.to_vec(),
        effort: None,
        thread: thread.map(str::to_owned),
        tools_read_only: true,
        force_tools_none: false,
        web_search: web_search.cloned(),
    };
    let (request_hash, prefix_hash) =
        prompt_hashes(model, instructions, tools, &request.input, previous_items);

    let (first_call, first_completion) =
        stream_summary_once(client, &request, &request_hash, prefix_hash.as_deref()).await?;
    // Record the first completed attempt immediately before awaiting any
    // cancellable fallback retry so a timeout or Stop cannot drop its usage.
    record_call(first_call);

    let first_had_tool_calls = first_completion
        .items
        .iter()
        .any(|item| matches!(item, Item::FunctionCall(_)));

    if !first_completion.truncated && first_had_tool_calls && !request.tools.is_empty() {
        warn!(
            model = %request.model,
            "compaction summary returned tool calls; retrying once with tool_choice=none"
        );
        request.force_tools_none = true;
        let (retry_hash, _) =
            prompt_hashes(model, instructions, &[], &request.input, previous_items);
        let (retry_call, retry_completion) =
            stream_summary_once(client, &request, &retry_hash, prefix_hash.as_deref()).await?;
        record_call(retry_call);
        return extract_summary(&retry_completion);
    }

    extract_summary(&first_completion)
}

async fn stream_summary_once(
    client: &dyn ResponsesClient,
    request: &Request,
    request_hash: &str,
    prefix_hash: Option<&str>,
) -> Result<(SummaryCall, crate::responses::Completion)> {
    let requested_at = SystemTime::now();
    let (sink, mut events) = mpsc::channel(64);
    let watch = async {
        let mut routing = None;
        let mut attempt_requested_at = None;
        let mut started_at = None;
        let mut first_item_at = None;
        let mut first_visible_at = None;
        let mut attempts: u32 = 1;
        while let Some(event) = events.recv().await {
            match event {
                StreamEvent::Answered(mut answered) => {
                    attempt_requested_at = answered.sent_at.take();
                    attempts = attempts.saturating_add(std::mem::take(&mut answered.auth_resends));
                    routing = Some(answered);
                }
                StreamEvent::Retry { discard: true, .. } => {
                    routing = None;
                    attempt_requested_at = None;
                    started_at = None;
                    first_item_at = None;
                    first_visible_at = None;
                    attempts = attempts.saturating_add(1);
                }
                StreamEvent::Raw(payload) => {
                    let now = SystemTime::now();
                    started_at.get_or_insert(now);
                    if starts_item(&payload) {
                        first_item_at.get_or_insert(now);
                    }
                }
                StreamEvent::TextDelta { delta, .. }
                | StreamEvent::ArgumentsDelta { delta, .. }
                    if !delta.is_empty() =>
                {
                    first_visible_at.get_or_insert_with(SystemTime::now);
                }
                StreamEvent::ItemAdded(item) if is_visible_added(&item) => {
                    first_visible_at.get_or_insert_with(SystemTime::now);
                }
                StreamEvent::ItemDone(item) if is_visible_done(&item) => {
                    first_visible_at.get_or_insert_with(SystemTime::now);
                }
                _ => {}
            }
        }
        (
            routing,
            attempt_requested_at,
            started_at,
            first_item_at,
            first_visible_at,
            attempts,
        )
    };
    let (
        completion,
        (routing, attempt_requested_at, started_at, first_item_at, first_visible_at, attempts),
    ) = tokio::join!(client.stream(request, sink), watch);
    let completion = completion?;
    let call = SummaryCall {
        response_id: completion.response_id.clone(),
        requested_at,
        attempt_requested_at,
        started_at,
        first_item_at,
        first_visible_at,
        completed_at: SystemTime::now(),
        attempts,
        usage: completion.usage.clone(),
        routing,
        request_hash: request_hash.to_owned(),
        prefix_hash: prefix_hash.map(str::to_owned),
    };
    debug!(
        input_tokens = completion.usage.input_tokens,
        cached_input_tokens = completion.usage.cached_input_tokens,
        cache_creation_input_tokens = completion.usage.cache_creation_input_tokens,
        force_tools_none = request.force_tools_none,
        "compaction summary usage"
    );
    Ok((call, completion))
}

fn extract_summary(completion: &crate::responses::Completion) -> Result<Vec<Item>> {
    let summary = completion
        .items
        .iter()
        .filter_map(Item::assistant_text)
        .collect::<Vec<_>>()
        .join("\n");
    let had_tool_calls = completion
        .items
        .iter()
        .any(|item| matches!(item, Item::FunctionCall(_)));
    if completion.truncated {
        Err(anyhow!("compaction summary hit the output token limit"))
    } else if summary.trim().is_empty() {
        Err(anyhow!("compaction summary was empty"))
    } else if had_tool_calls {
        Err(anyhow!("compaction summary returned tool calls"))
    } else {
        Ok(vec![Item::user_text(format!(
            "{SUMMARY_HEADER}\n\n{summary}"
        ))])
    }
}

pub const SUMMARY_HEADER: &str = "Context summary (earlier conversation compacted):";

pub const SCRATCHPAD_HINT: &str = "The thread's scratchpad below is durable state that stays in context after compaction. Do not repeat what it already records; summarize only what it lacks.";

/// `SUMMARY_PROMPT`, followed by the scratchpad and `SCRATCHPAD_HINT` when
/// the thread keeps one.
pub fn summary_prompt(scratchpad: &str) -> String {
    let scratchpad = scratchpad.trim();
    if scratchpad.is_empty() {
        return SUMMARY_PROMPT.to_owned();
    }
    format!("{SUMMARY_PROMPT}\n\n{SCRATCHPAD_HINT}\n\n<scratchpad>\n{scratchpad}\n</scratchpad>")
}

fn without_images(message: &Message) -> Message {
    Message {
        kind: message.kind,
        role: message.role,
        content: message
            .content
            .iter()
            .filter(|part| !matches!(part, Content::Other))
            .map(|part| match part {
                Content::InputImage { .. } => Content::input_text("[image omitted]"),
                other => other.clone(),
            })
            .collect(),
        phase: message.phase.clone(),
        native_step: None,
        id: message.id.clone(),
    }
}

fn is_user_message(item: &Item) -> bool {
    matches!(item, Item::Message(message) if message.role == Role::User)
}

fn is_text_message(item: &Item) -> bool {
    matches!(item, Item::Message(message) if matches!(message.role, Role::User | Role::Assistant))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item::{FunctionCallTag, MessageTag};

    fn assistant(text: &str) -> Item {
        Item::Message(Message {
            kind: MessageTag::Message,
            role: Role::Assistant,
            content: vec![Content::output_text(text)],
            phase: None,
            native_step: None,
            id: None,
        })
    }

    fn turn(n: usize, output_chars: usize) -> Vec<Item> {
        vec![
            Item::user_text(format!("user {n}")),
            Item::FunctionCall(FunctionCall {
                kind: FunctionCallTag::FunctionCall,
                call_id: format!("call_{n}"),
                name: "bash".into(),
                arguments: r#"{"command":"ls"}"#.into(),
                native_step: None,
                id: None,
            }),
            Item::function_call_output(format!("call_{n}"), "x".repeat(output_chars)),
            assistant(&format!("assistant {n}")),
        ]
    }

    fn budget(keep_tokens: u64, keep_messages: usize) -> Budget {
        Budget {
            window: 1000,
            threshold: 0.8,
            reserved_output_tokens: 0,
            keep_tokens,
            keep_messages,
            max_trigger_tokens: None,
        }
    }

    fn encrypted_reasoning(encoded_len: usize) -> Item {
        Item::Reasoning(crate::item::Reasoning {
            kind: crate::item::ReasoningTag::Reasoning,
            id: "rs".into(),
            summary: Vec::new(),
            content: Vec::new(),
            encrypted_content: Some("e".repeat(encoded_len)),
            native_step: None,
            source: None,
        })
    }

    #[test]
    fn reasoning_tokens_follow_codex() {
        assert_eq!(reasoning_tokens(0), 0);
        assert_eq!(reasoning_tokens(866), 0);
        assert_eq!(reasoning_tokens(868), 1);
        assert_eq!(reasoning_tokens(4_000), 588);
    }

    #[test]
    fn without_a_provider_total_the_serialized_estimate_stands() {
        let mut history = turn(0, 4_000);
        history.insert(1, encrypted_reasoning(40_000));
        let serialized = 500 + estimate_total(&history);
        assert_eq!(context_tokens(&history, serialized, None), serialized);
        let reset = Calibration {
            total_tokens: 0,
            estimate: 0,
            reasoning_included: Some(false),
        };
        assert_eq!(
            context_tokens(&history, serialized, Some(reset)),
            serialized
        );
    }

    #[test]
    fn provider_total_counts_what_changed_since_and_past_reasoning() {
        let mut history = turn(0, 10);
        history.insert(1, encrypted_reasoning(40_000));
        history.extend(turn(1, 10));
        let calibration = Calibration {
            total_tokens: 1_000,
            estimate: 500 + estimate_total(&history),
            reasoning_included: None,
        };
        history.push(Item::function_call_output("call_late", "y".repeat(8_000)));
        let late = estimate_total(&history[history.len() - 1..]);
        let estimated = 500 + estimate_total(&history);
        assert_eq!(
            context_tokens(&history, estimated, Some(calibration)),
            1_000 + reasoning_tokens(40_000) + late
        );
        let included = Calibration {
            reasoning_included: Some(true),
            ..calibration
        };
        assert_eq!(
            context_tokens(&history, estimated, Some(included)),
            1_000 + late
        );
        assert!(context_tokens(&history, estimated, Some(calibration)) < estimated);
        let bigger_prompt = estimated + 3_000;
        assert_eq!(
            context_tokens(&history, bigger_prompt, Some(included)),
            1_000 + late + 3_000
        );
    }

    /// The three compactions the cache monitor recorded on 2026-11-02/03, as
    /// numbers only: the provider's last total, the encrypted reasoning lengths
    /// before and after the latest user message, and the unsent tool output.
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Recorded {
        at: String,
        provider_total: u64,
        past_reasoning: Vec<(usize, usize)>,
        current_reasoning: Vec<(usize, usize)>,
        tail_output_bytes: usize,
        tail_call_id_bytes: usize,
        past_reasoning_tokens: u64,
        codex_total: u64,
        codex_tail_tokens: u64,
        serialized_estimate: u64,
    }

    #[test]
    fn recorded_compactions_stay_under_the_trigger() {
        let recorded: Vec<Recorded> =
            serde_json::from_str(include_str!("compaction_replay.json")).unwrap();
        assert_eq!(recorded.len(), 3);
        let trigger = 780_000;
        for compaction in recorded {
            let reasoning = |histogram: &[(usize, usize)]| -> Vec<Item> {
                histogram
                    .iter()
                    .flat_map(|&(len, count)| (0..count).map(move |_| encrypted_reasoning(len)))
                    .collect()
            };
            let mut history = reasoning(&compaction.past_reasoning);
            history.push(Item::user_text("next"));
            history.extend(reasoning(&compaction.current_reasoning));
            history.push(assistant("done"));
            history.push(Item::function_call_output(
                "c".repeat(compaction.tail_call_id_bytes),
                "y".repeat(compaction.tail_output_bytes),
            ));
            let tail = estimate_total(&history[history.len() - 1..]);
            assert!(tail >= compaction.codex_tail_tokens, "{}", compaction.at);
            assert_eq!(
                past_reasoning_tokens(&history),
                compaction.past_reasoning_tokens,
                "{}",
                compaction.at
            );
            let calibration = Calibration {
                total_tokens: compaction.provider_total,
                estimate: estimate_total(&history[..history.len() - 1]),
                reasoning_included: None,
            };
            let used = context_tokens(&history, estimate_total(&history), Some(calibration));
            assert_eq!(
                used,
                compaction.codex_total - compaction.codex_tail_tokens + tail,
                "{}",
                compaction.at
            );
            assert!(used < trigger, "{}: {used}", compaction.at);
            assert!(
                compaction.serialized_estimate >= trigger,
                "{}",
                compaction.at
            );
        }
    }

    #[test]
    fn a_history_over_the_trigger_still_compacts() {
        let budget = budget(0, 0);
        let mut history = turn(0, 10);
        history.insert(1, encrypted_reasoning(4_000));
        history.extend(turn(1, 10));
        let calibration = Calibration {
            total_tokens: 600,
            estimate: estimate_total(&history),
            reasoning_included: None,
        };
        history.push(Item::function_call_output("call_late", "y".repeat(800)));
        let estimated = estimate_total(&history);
        assert!(context_tokens(&history, estimated, Some(calibration)) >= budget.trigger());
    }

    #[test]
    fn reasoning_after_the_latest_user_message_is_already_in_the_total() {
        let mut history = vec![Item::user_text("go"), encrypted_reasoning(40_000)];
        assert_eq!(past_reasoning_tokens(&history), 0);
        history.push(Item::user_text("next"));
        assert_eq!(past_reasoning_tokens(&history), reasoning_tokens(40_000));
    }

    #[test]
    fn summary_prompt_carries_the_scratchpad_only_when_present() {
        assert_eq!(summary_prompt(""), SUMMARY_PROMPT);
        assert_eq!(summary_prompt("  \n"), SUMMARY_PROMPT);
        let prompt = summary_prompt("- waiting on CI for PR #12\n");
        assert!(prompt.starts_with(SUMMARY_PROMPT));
        assert!(prompt.contains(SCRATCHPAD_HINT));
        assert!(prompt.ends_with("<scratchpad>\n- waiting on CI for PR #12\n</scratchpad>"));
    }

    #[test]
    fn image_estimates_ignore_encoding_size_and_charge_each_image() {
        let text = Content::input_text("describe these images");
        let text_tokens = estimate_tokens(&Item::user(vec![text.clone()]));
        for encoded_bytes in [4, 1_398_104, 8_388_608] {
            let image = Content::InputImage {
                image_url: format!("data:image/png;base64,{}", "A".repeat(encoded_bytes)),
            };
            let one = Item::user(vec![text.clone(), image.clone()]);
            let two = Item::user(vec![image.clone(), text.clone(), image]);
            assert_eq!(estimate_tokens(&one), text_tokens + 4_096);
            assert_eq!(estimate_tokens(&two), text_tokens + 8_192);
            assert_eq!(estimate_total(&[one, two]), text_tokens * 2 + 12_288);
        }
    }

    #[test]
    fn image_estimates_preserve_text_and_message_metadata_accounting() {
        let mut item = assistant(&"escaped \"text\"\n".repeat(1000));
        let Item::Message(message) = &mut item else {
            unreachable!();
        };
        message.phase = Some("commentary".into());
        message.id = Some("message-id".into());
        let text_tokens = (serde_json::to_string(&item).unwrap().len() as u64).div_ceil(4);
        assert_eq!(estimate_tokens(&item), text_tokens);
        let Item::Message(message) = &mut item else {
            unreachable!();
        };
        message.content.push(Content::InputImage {
            image_url: "https://example.com/image.png".into(),
        });
        assert_eq!(estimate_tokens(&item), text_tokens + 4_096);
    }

    #[test]
    fn estimates_preserve_reasoning_and_native_replay_accounting() {
        let native = json!({
            "type": "thought",
            "signature": "s".repeat(4000),
            "text": "native reasoning".repeat(1000),
        });
        let native_tokens = (serde_json::to_string(&native).unwrap().len() as u64).div_ceil(4);
        for mut value in [
            json!({"type": "message", "role": "assistant", "content": [
                {"type": "output_text", "text": "visible text"},
                {"type": "input_image", "image_url": "data:image/png;base64,AAAA"}
            ]}),
            json!({"type": "reasoning", "id": "reasoning", "summary": [],
                "encrypted_content": "opaque".repeat(1000)}),
            json!({"type": "function_call", "call_id": "call", "name": "bash",
                "arguments": "{}"}),
        ] {
            let item: Item = serde_json::from_value(value.clone()).unwrap();
            if !matches!(item, Item::Message(_)) {
                assert_eq!(
                    estimate_tokens(&item),
                    (serde_json::to_string(&item).unwrap().len() as u64).div_ceil(4)
                );
            }
            value["native_step"] = native.clone();
            let item: Item = serde_json::from_value(value).unwrap();
            assert_eq!(estimate_tokens(&item), native_tokens);
        }
    }

    #[test]
    fn requested_compaction_bounds_an_oversized_recent_turn_but_keeps_unseen_items() {
        let budget = Budget {
            window: 20_000,
            ..budget(100, 1)
        };
        let mut history = turn(1, 20_000);
        history.extend(turn(2, 8_000));
        for n in 3..23 {
            history.extend(turn(n, 8_000).into_iter().skip(1));
        }
        let sent = history.len();
        history.push(Item::user_text("unseen request"));
        let plan = requested_plan(&history, sent, &budget).unwrap();
        assert_eq!(plan.split, sent);
        match plan.summary {
            Summary::Local(items) => assert!(estimate_total(&items) <= budget.target()),
            Summary::Model { input, fallback } => {
                assert!(estimate_total(&input) <= budget.trigger());
                assert!(estimate_total(&fallback) <= budget.target());
            }
        }
    }

    #[test]
    fn requested_compaction_keeps_small_history_even_with_removable_reasoning() {
        let history = vec![
            Item::user_text("compact"),
            serde_json::from_value(json!({
                "type": "reasoning", "id": "reasoning", "summary": [],
                "encrypted_content": "opaque"
            }))
            .unwrap(),
        ];
        assert!(estimate_total(&clear_tools(&history, 2)) < estimate_total(&history));
        assert!(requested_plan(&history, history.len(), &budget(100, 2)).is_none());
    }

    #[test]
    fn requested_compaction_summarizes_text_history_even_with_durable_copies() {
        let history = vec![
            Item::user_text("a".repeat(6_000)),
            Durable::Workspace.item("/workspace/repo"),
            assistant("noted"),
            Item::user_text("compact now"),
        ];
        // A window whose trigger holds the whole head, so nothing is bounded away.
        let budget = Budget {
            window: 10_000,
            ..budget(20_000, 1)
        };
        let plan = requested_plan(&history, history.len(), &budget).expect("a plan");
        let Summary::Model { input, fallback } = plan.summary else {
            panic!(
                "stripping durable copies that are immediately re-appended must not short-circuit requested compaction to Summary::Local"
            );
        };
        assert_eq!(
            Durable::Workspace.last_body(&input),
            Some("/workspace/repo"),
            "Summary::Model input preserves durable copies so the cached prompt prefix stays intact"
        );
        assert!(
            !fallback.iter().any(Durable::is_copy),
            "fallback snapshot still strips durable copies"
        );
    }

    #[test]
    fn late_results_fill_their_placeholders_instead_of_duplicating() {
        let mut history = turn(1, 1);
        history[2] = Item::function_call_output("call_1", NOT_YET_AVAILABLE);
        history.push(Item::user_text("later"));
        history.push(Item::function_call_output("call_1", "finished"));
        fill_placeholders(&mut history);
        let outputs: Vec<&str> = history
            .iter()
            .filter_map(|item| match item {
                Item::FunctionCallOutput(output) => Some(output.output.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(outputs, ["finished"]);
        assert!(
            matches!(&history[2], Item::FunctionCallOutput(output) if output.output == "finished")
        );
    }

    #[test]
    fn one_long_turn_compacts_its_own_tool_activity_without_the_model() {
        let budget = Budget {
            window: 10_000,
            threshold: 0.8,
            reserved_output_tokens: 0,
            keep_tokens: 2_000,
            keep_messages: 2,
            max_trigger_tokens: None,
        };
        let mut history = turn(1, 100);
        history.push(Item::user_text("run the whole test suite"));
        for n in 0..20 {
            history.extend(turn(100 + n, 2_000).into_iter().skip(1).take(2));
        }
        let before = estimate_total(&history);
        assert!(before > budget.trigger(), "{before}");
        let plan = plan(&history, history.len(), &budget, None).expect("a plan");
        assert_eq!(plan.split, history.len());
        let Summary::Local(items) = plan.summary else {
            panic!("clearing tool output is enough; no model call");
        };
        assert!(estimate_total(&items) <= budget.target());
        let text = serde_json::to_string(&items).unwrap();
        assert!(text.contains("run the whole test suite"), "{text}");
        assert!(text.contains(&"x".repeat(2_000)), "the latest output stays");
    }

    #[test]
    fn a_long_history_compacts_to_a_bounded_head_without_the_model() {
        let budget = Budget {
            window: 1_000_000,
            threshold: 0.8,
            reserved_output_tokens: 20_000,
            keep_tokens: 20_000,
            keep_messages: 4,
            max_trigger_tokens: None,
        };
        let history: Vec<Item> = (0..400)
            .flat_map(|n| {
                let mut turn = turn(n, 2_000);
                turn[3] = assistant(&format!("assistant {n} {}", "z".repeat(2_000)));
                turn
            })
            .collect();
        assert!(estimate_total(&clear_tools(&history, 0)) > 2 * MAX_HEAD_TOKENS);
        let plan = plan(&history, history.len(), &budget, None).expect("a plan");
        let Summary::Local(items) = plan.summary else {
            panic!("trimming and dropping old turns is enough; no model call");
        };
        assert!(estimate_total(&items) <= MAX_HEAD_TOKENS);
        let text = serde_json::to_string(&items).unwrap();
        assert!(text.contains(DROP_NOTICE) && text.contains(TRIM_NOTICE));
        assert!(!text.contains("\"user 0\""), "the oldest turns are dropped");
        let last_head_turn = history[plan.split - 4].clone();
        assert!(
            text.contains(&serde_json::to_string(&last_head_turn).unwrap()),
            "the newest compacted turn survives verbatim"
        );
        let calls = |items: &[Item]| {
            items
                .iter()
                .filter(|item| matches!(item, Item::FunctionCall(_)))
                .count()
        };
        let users = items.iter().filter(|item| is_user_message(item)).count();
        assert!(
            calls(&items) > 0 && calls(&items) < users,
            "recent turns keep their tool calls; older turns keep only text"
        );
    }

    #[test]
    fn trigger_leaves_room_for_the_reply() {
        let b = Budget {
            window: 200_000,
            threshold: 0.8,
            reserved_output_tokens: 20_000,
            keep_tokens: 0,
            keep_messages: 0,
            max_trigger_tokens: None,
        };
        assert_eq!(b.trigger(), 140_000);
        assert_eq!(b.target(), 70_000);
    }

    #[test]
    fn trigger_caps_large_windows_and_preserves_small_windows() {
        let large_uncapped = Budget {
            window: 1_000_000,
            threshold: 0.8,
            reserved_output_tokens: 20_000,
            keep_tokens: 5_000,
            keep_messages: 1,
            max_trigger_tokens: None,
        };
        assert_eq!(large_uncapped.trigger(), 780_000);
        assert_eq!(large_uncapped.effective_span(), 1_000_000);

        let large_capped = Budget {
            max_trigger_tokens: Some(180_000),
            ..large_uncapped
        };
        assert_eq!(large_capped.trigger(), 180_000);
        assert_eq!(large_capped.target(), 90_000);
        assert_eq!(large_capped.effective_span(), 200_000);

        // Zero disables the cap.
        let zero_cap = Budget {
            max_trigger_tokens: Some(0),
            ..large_uncapped
        };
        assert_eq!(zero_cap.trigger(), 780_000);

        // Smaller windows stay on their window-based trigger.
        let small_128k = Budget {
            window: 128_000,
            ..large_capped
        };
        assert_eq!(small_128k.trigger(), 82_400);
        assert_eq!(small_128k.effective_span(), 128_000);

        let small_32k = Budget {
            window: 32_000,
            ..large_capped
        };
        assert_eq!(small_32k.trigger(), 5_600);
        assert_eq!(small_32k.effective_span(), 32_000);

        // A cap configured below keep_tokens stays strictly above keep_tokens.
        let tiny_cap = Budget {
            max_trigger_tokens: Some(1_000),
            ..large_uncapped
        };
        assert_eq!(tiny_cap.trigger(), 5_001);
        assert!(tiny_cap.trigger() > tiny_cap.keep_tokens);
    }

    #[test]
    fn tail_is_widened_to_a_turn_boundary_and_leaves_a_head() {
        let history: Vec<Item> = (1..=4).flat_map(|n| turn(n, 10)).collect();
        assert_eq!(tail_start(&history, &budget(0, 1)), 12);
        assert_eq!(tail_start(&history, &budget(0, 3)), 8);
        assert_eq!(tail_start(&history, &budget(0, 100)), 4);
        assert_eq!(tail_start(&history, &budget(10_000, 1)), 4);
        assert_eq!(tail_start(&turn(1, 10), &budget(0, 1)), 4);
        assert_eq!(tail_start(&[], &budget(0, 1)), 0);
    }

    #[test]
    fn clearing_keeps_short_outputs_and_call_signatures() {
        let mut head = turn(1, 2000);
        head.extend(turn(2, 20));
        head.extend(turn(3, 20));
        head.push(Item::FunctionCall(FunctionCall {
            kind: FunctionCallTag::FunctionCall,
            call_id: "big".into(),
            name: "write_file".into(),
            arguments: format!(r#"{{"path":"a.rs","content":"{}"}}"#, "y".repeat(2000)),
            native_step: None,
            id: None,
        }));
        let cleared = clear_tools(&head, 0);
        assert_eq!(cleared.len(), head.len());
        let first_output = serde_json::to_string(&cleared[2]).unwrap();
        assert!(
            first_output.contains("cleared during compaction: 2000 chars"),
            "{first_output}"
        );
        let second_output = serde_json::to_string(&cleared[6]).unwrap();
        assert!(second_output.contains(&"x".repeat(20)), "{second_output}");
        let Item::FunctionCall(call) = &cleared[12] else {
            panic!("call kept");
        };
        assert_eq!(call.name, "write_file");
        assert!(serde_json::from_str::<serde_json::Value>(&call.arguments).is_ok());
        assert!(!call.arguments.contains("yyyy"));
        assert!(estimate_total(&cleared) < estimate_total(&head) / 4);
    }

    #[test]
    fn clearing_and_trimming_preserve_message_phase() {
        for phase in [
            None,
            Some("commentary"),
            Some("final_answer"),
            Some("future_phase"),
        ] {
            let mut item = assistant("reply");
            let Item::Message(message) = &mut item else {
                unreachable!();
            };
            message.phase = phase.map(str::to_owned);
            message.content.push(Content::InputImage {
                image_url: "data:image/png;base64,AAAA".into(),
            });
            let head = [item];
            for compacted in [clear_tools(&head, 0), trim(&head)] {
                let Item::Message(message) = compacted.last().unwrap() else {
                    panic!("assistant message must survive compaction");
                };
                assert_eq!(message.phase.as_deref(), phase);
                assert_eq!(
                    message.content,
                    vec![
                        Content::output_text("reply"),
                        Content::input_text("[image omitted]"),
                    ]
                );
            }
        }
    }

    #[test]
    fn clearing_protects_the_most_recent_outputs() {
        let mut head = turn(1, 2000);
        head.extend(turn(2, 2000));
        head.extend(turn(3, 2000));
        let cleared = clear_tools(&head, PROTECTED_RECENT_OUTPUTS);
        let text = |index: usize| serde_json::to_string(&cleared[index]).unwrap();
        assert!(text(2).contains("cleared during compaction"), "{}", text(2));
        assert!(text(6).contains(&"x".repeat(2000)), "{}", text(6));
        assert!(text(10).contains(&"x".repeat(2000)), "{}", text(10));
    }

    #[test]
    fn trim_keeps_text_and_drops_tools_and_images() {
        let mut head = turn(1, 50);
        head.push(Item::user(vec![
            Content::input_text("look"),
            Content::InputImage {
                image_url: "data:image/png;base64,AAAA".into(),
            },
        ]));
        let trimmed = trim(&head);
        assert_eq!(trimmed.len(), 4);
        assert!(matches!(&trimmed[0], Item::Message(m) if m.role == Role::Developer));
        assert_eq!(trimmed[2].assistant_text().as_deref(), Some("assistant 1"));
        let text = serde_json::to_string(&trimmed[3]).unwrap();
        assert!(
            text.contains("[image omitted]") && !text.contains("base64"),
            "{text}"
        );
    }

    #[test]
    fn open_calls_in_a_head_get_placeholder_outputs() {
        let call = |id: &str| {
            Item::FunctionCall(FunctionCall {
                kind: FunctionCallTag::FunctionCall,
                call_id: id.into(),
                name: "bash".into(),
                arguments: "{}".into(),
                native_step: None,
                id: None,
            })
        };
        let mut head = vec![
            Item::user_text("first"),
            call("a"),
            Item::function_call_output("a", "done a"),
            call("b"),
            Item::user_text("steer while b runs"),
        ];
        let tail = vec![Item::function_call_output("c", "elsewhere")];
        assert_eq!(answer_open_calls(&mut head, &tail), 1);
        assert!(matches!(head.last(), Some(Item::FunctionCallOutput(o)) if o.call_id == "b"));
        assert_eq!(answer_open_calls(&mut head, &tail), 0);
        let mut answered_in_tail = vec![call("d")];
        assert_eq!(
            answer_open_calls(
                &mut answered_in_tail,
                &[Item::function_call_output("d", "x")]
            ),
            0,
            "an output in the tail counts"
        );
    }

    #[test]
    fn repair_pairs_every_call_and_output() {
        let mut items = vec![
            Item::user_text("go"),
            Item::function_call_output("gone", "late text"),
            Item::FunctionCall(FunctionCall {
                kind: FunctionCallTag::FunctionCall,
                call_id: "open".into(),
                name: "bash".into(),
                arguments: "{}".into(),
                native_step: None,
                id: None,
            }),
            Item::user_text("next"),
        ];
        let none = HashSet::new();
        assert_eq!(repair(&mut items, &none), 2);
        let text = serde_json::to_string(&items).unwrap();
        assert!(text.contains("whose call was compacted") && text.contains("late text"));
        assert!(!text.contains("\"call_id\":\"gone\""));
        assert!(matches!(&items[2], Item::FunctionCall(c) if c.call_id == "open"));
        assert!(matches!(&items[3], Item::FunctionCallOutput(o) if o.call_id == "open"));
        assert_eq!(
            repair(&mut items, &none),
            0,
            "a repaired history is a fixed point"
        );
        let mut running = vec![
            Item::user_text("go"),
            Item::FunctionCall(FunctionCall {
                kind: FunctionCallTag::FunctionCall,
                call_id: "live".into(),
                name: "bash".into(),
                arguments: "{}".into(),
                native_step: None,
                id: None,
            }),
        ];
        assert_eq!(
            repair(&mut running, &HashSet::from(["live".to_owned()])),
            0,
            "a running call is not an orphan"
        );
    }

    #[test]
    fn bound_drops_an_output_whose_call_went_with_its_turn() {
        let call = |id: &str| {
            Item::FunctionCall(FunctionCall {
                kind: FunctionCallTag::FunctionCall,
                call_id: id.into(),
                name: "bash".into(),
                arguments: "{}".into(),
                native_step: None,
                id: None,
            })
        };
        let items = vec![
            Item::user_text("x".repeat(400)),
            call("slow"),
            Item::user_text("steer while slow runs"),
            Item::function_call_output("slow", "y".repeat(400)),
            assistant("reply"),
        ];
        let bounded = bound(items, 150);
        let text = serde_json::to_string(&bounded).unwrap();
        assert!(!text.contains("\"call_id\":\"slow\""), "{text}");
        assert!(
            text.contains("steer while slow runs") && text.contains(DROP_NOTICE),
            "{text}"
        );
    }

    #[test]
    fn bound_drops_whole_turns_from_the_front() {
        let history: Vec<Item> = (1..=4).flat_map(|n| turn(n, 400)).collect();
        let per_turn = estimate_total(&turn(1, 400));
        let bounded = bound(history.clone(), per_turn * 2 + 10);
        assert!(matches!(&bounded[0], Item::Message(m) if m.role == Role::Developer));
        let text = serde_json::to_string(&bounded).unwrap();
        assert!(
            !text.contains("user 1") && !text.contains("user 2"),
            "{text}"
        );
        assert!(text.contains("user 3") && text.contains("user 4"), "{text}");
        assert_eq!(bound(history.clone(), u64::MAX), history);
    }

    /// One request worked on through many tool steps, as a persistent
    /// coordinator's turn can run for days.
    fn long_turn(steps: usize, output_chars: usize) -> Vec<Item> {
        let mut items = vec![Item::user_text("the request")];
        for n in 0..steps {
            items.push(Item::FunctionCall(FunctionCall {
                kind: FunctionCallTag::FunctionCall,
                call_id: format!("step_{n}"),
                name: "bash".into(),
                arguments: r#"{"command":"ls"}"#.into(),
                native_step: None,
                id: None,
            }));
            items.push(Item::function_call_output(
                format!("step_{n}"),
                "x".repeat(output_chars),
            ));
            items.push(assistant(&format!("progress {n}")));
        }
        items
    }

    #[test]
    fn bound_drops_the_oldest_work_of_a_turn_too_long_on_its_own() {
        let history = long_turn(40, 400);
        let bounded = bound(history.clone(), estimate_total(&history) / 4);
        assert!(estimate_total(&bounded) <= estimate_total(&history) / 4);
        assert!(matches!(&bounded[0], Item::Message(m) if m.role == Role::User));
        assert_eq!(bounded[1], Item::developer_text(DROP_NOTICE));
        assert_eq!(bounded.last(), history.last(), "the newest work stays");
        let text = serde_json::to_string(&bounded).unwrap();
        assert!(!text.contains("progress 0") && text.contains("progress 39"));
        let mut repaired = bounded.clone();
        assert_eq!(repair(&mut repaired, &HashSet::new()), 0, "{text}");
        let again = bound(bounded.clone(), estimate_total(&bounded) / 2);
        let notices = again
            .iter()
            .filter(|item| **item == Item::developer_text(DROP_NOTICE))
            .count();
        assert_eq!(notices, 1, "a second pass keeps one note");
    }

    #[test]
    fn a_turn_whose_opening_alone_is_over_keeps_all_its_work() {
        let mut history = long_turn(20, 400);
        history[0] = Item::user_text("q".repeat(4 * MAX_HEAD_TOKENS as usize));
        assert_eq!(bound(history.clone(), MAX_HEAD_TOKENS), history);
        let capped = cap(history.clone());
        let text = serde_json::to_string(&capped).unwrap();
        assert!(text.contains("progress 0") && text.contains("progress 19"));
    }

    #[test]
    fn a_turn_too_long_on_its_own_compacts_under_the_trigger() {
        let budget = Budget {
            window: 1_000_000,
            threshold: 0.78,
            reserved_output_tokens: 0,
            keep_tokens: 20_000,
            keep_messages: 4,
            max_trigger_tokens: None,
        };
        let history = long_turn(5_000, 400);
        assert!(estimate_total(&history) > budget.trigger());
        let plan = plan(&history, history.len(), &budget, None).expect("a plan");
        let compacted = match plan.summary {
            Summary::Local(items) => items,
            Summary::Model { input, fallback } => {
                assert!(estimate_total(&input) <= MAX_HEAD_TOKENS);
                fallback
            }
        };
        assert!(estimate_total(&compacted) <= budget.target());
        assert!(matches!(&compacted[0], Item::Message(m) if m.role == Role::User));
    }

    #[tokio::test]
    async fn summarize_records_first_visible_attempt_requested_at_and_retry_attempts() {
        use std::pin::Pin;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, UNIX_EPOCH};

        struct FakeClient(AtomicUsize);
        impl ResponsesClient for FakeClient {
            fn stream<'a>(
                &'a self,
                _request: &'a Request,
                sink: crate::responses::EventSink,
            ) -> Pin<
                Box<
                    dyn std::future::Future<Output = Result<crate::responses::Completion>>
                        + Send
                        + 'a,
                >,
            > {
                let call_no = self.0.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    assert_eq!(call_no, 0);
                    let first_sent = UNIX_EPOCH + Duration::from_secs(1_791_000_000);
                    let retry_sent = UNIX_EPOCH + Duration::from_secs(1_791_000_030);
                    let _ = sink
                        .send(StreamEvent::Answered(
                            Routing::default().with_sent_at(first_sent),
                        ))
                        .await;
                    let _ = sink
                        .send(StreamEvent::Raw(
                            json!({"type": "response.output_item.added", "item": {"type": "reasoning"}}),
                        ))
                        .await;
                    let _ = sink
                        .send(StreamEvent::TextDelta {
                            item_id: "m0".into(),
                            delta: "discarded".into(),
                        })
                        .await;
                    let _ = sink
                        .send(StreamEvent::Retry {
                            retry: None,
                            discard: true,
                        })
                        .await;
                    let _ = sink
                        .send(StreamEvent::Answered(
                            Routing {
                                model: Some("m".into()),
                                ..Routing::default()
                            }
                            .with_attempt(retry_sent, 1),
                        ))
                        .await;
                    let _ = sink
                        .send(StreamEvent::ItemAdded(Item::Other(
                            json!({"type": "unknown_hidden_record"}),
                        )))
                        .await;
                    let _ = sink
                        .send(StreamEvent::Raw(
                            json!({"type": "response.output_item.added", "item": {"type": "reasoning"}}),
                        ))
                        .await;
                    let _ = sink
                        .send(StreamEvent::ReasoningDelta {
                            item_id: "r1".into(),
                            delta: "thinking...".into(),
                        })
                        .await;
                    let _ = sink
                        .send(StreamEvent::TextDelta {
                            item_id: "m1".into(),
                            delta: "## Task\nDone.".into(),
                        })
                        .await;
                    Ok(crate::responses::Completion {
                        items: vec![assistant("## Task\nDone.")],
                        usage: Usage {
                            output_tokens: 12,
                            ..Usage::default()
                        },
                        response_id: "resp_2".into(),
                        truncated: false,
                        paused: false,
                        account: None,
                    })
                })
            }
        }

        let client = FakeClient(AtomicUsize::new(0));
        let summarized = summarize(
            &client,
            Summarize {
                model: "m",
                instructions: "",
                tools: &[],
                scratchpad: "",
                input: &[Item::user_text("hi")],
                thread: Some("t-1"),
                previous_items: None,
                web_search: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            summarized.call.attempt_requested_at,
            Some(UNIX_EPOCH + Duration::from_secs(1_791_000_030))
        );
        // 1 initial + 1 discarded stream retry + 1 auth resend on the winning attempt.
        assert_eq!(summarized.call.attempts, 3);
        assert!(summarized.call.first_item_at.is_some());
        assert!(summarized.call.first_visible_at.is_some());
        assert!(summarized.call.first_visible_at >= summarized.call.first_item_at);
        let routing = summarized.call.routing.as_ref().unwrap();
        assert!(routing.sent_at.is_none());
        assert_eq!(routing.auth_resends, 0);
    }

    #[test]
    fn preserve_tool_choice_on_compaction_keeps_auto_until_forced_none() {
        let tools = vec![json!({
            "type": "function",
            "name": "read_file",
            "description": "Read a file",
            "parameters": {"type": "object", "properties": {}},
        })];
        let request = Request {
            model: "open-weights-model".into(),
            instructions: "sys".into(),
            input: vec![Item::user_text("summarize")],
            tools,
            effort: None,
            thread: Some("t-1".into()),
            tools_read_only: true,
            force_tools_none: false,
            web_search: None,
        };
        let default_dialect = crate::dialect::Dialect::default();
        let preserve_dialect = crate::dialect::Dialect {
            preserve_tool_choice_on_compaction: true,
            ..crate::dialect::Dialect::default()
        };

        assert_eq!(request.body_for(&default_dialect)["tool_choice"], "none");
        assert_eq!(request.body_for(&preserve_dialect)["tool_choice"], "auto");
        assert_eq!(
            crate::chat::body(&request, &default_dialect)["tool_choice"],
            "none"
        );
        assert_eq!(
            crate::chat::body(&request, &preserve_dialect)["tool_choice"],
            "auto"
        );

        let mut forced = request.clone();
        forced.force_tools_none = true;
        assert_eq!(forced.body_for(&preserve_dialect)["tool_choice"], "none");
        assert_eq!(
            crate::chat::body(&forced, &preserve_dialect)["tool_choice"],
            "none"
        );
    }

    #[tokio::test]
    async fn summarize_retries_once_with_forced_none_when_tool_calls_are_returned() {
        use std::sync::Mutex;

        struct ScriptedSummaryClient {
            replies: Mutex<Vec<Result<crate::responses::Completion>>>,
            seen: Mutex<Vec<Request>>,
        }

        impl ResponsesClient for ScriptedSummaryClient {
            fn stream<'a>(
                &'a self,
                request: &'a Request,
                _sink: crate::responses::EventSink,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Result<crate::responses::Completion>>
                        + Send
                        + 'a,
                >,
            > {
                self.seen.lock().unwrap().push(request.clone());
                let next = self.replies.lock().unwrap().remove(0);
                Box::pin(async move { next })
            }
        }

        let tool_call = Item::FunctionCall(FunctionCall {
            kind: FunctionCallTag::FunctionCall,
            call_id: "c1".into(),
            name: "read_file".into(),
            arguments: r#"{"path":"README.md"}"#.into(),
            native_step: None,
            id: None,
        });
        let tools = vec![json!({
            "type": "function",
            "name": "read_file",
            "description": "Read a file",
            "parameters": {"type": "object", "properties": {}},
        })];

        // Case 1: Empty assistant text + tool call -> retries once with force_tools_none=true.
        let client = ScriptedSummaryClient {
            replies: Mutex::new(vec![
                Ok(crate::responses::Completion {
                    items: vec![tool_call.clone()],
                    usage: Usage {
                        input_tokens: 100,
                        cached_input_tokens: 92,
                        output_tokens: 10,
                        total_tokens: 110,
                        ..Usage::default()
                    },
                    response_id: "resp_tool_call".into(),
                    truncated: false,
                    paused: false,
                    account: None,
                }),
                Ok(crate::responses::Completion {
                    items: vec![assistant("## Task\nRecovered cleanly.")],
                    usage: Usage {
                        input_tokens: 100,
                        output_tokens: 20,
                        total_tokens: 120,
                        ..Usage::default()
                    },
                    response_id: "resp_retry_summary".into(),
                    truncated: false,
                    paused: false,
                    account: None,
                }),
            ]),
            seen: Mutex::new(Vec::new()),
        };

        let summarized = summarize(
            &client,
            Summarize {
                model: "open-weights-model",
                instructions: "sys",
                tools: &tools,
                scratchpad: "",
                input: &[Item::user_text("hi")],
                thread: Some("t-1"),
                previous_items: None,
                web_search: None,
            },
        )
        .await
        .unwrap();

        {
            let seen = client.seen.lock().unwrap();
            assert_eq!(seen.len(), 2);
            assert!(seen[0].tools_read_only && !seen[0].force_tools_none);
            assert!(seen[1].tools_read_only && seen[1].force_tools_none);
        }
        assert_eq!(summarized.prior_calls.len(), 1);
        assert_eq!(summarized.prior_calls[0].response_id, "resp_tool_call");
        assert_eq!(summarized.call.response_id, "resp_retry_summary");
        let summary_items = summarized.summary.unwrap();
        assert_eq!(summary_items.len(), 1);
        assert!(
            serde_json::to_string(&summary_items[0])
                .unwrap()
                .contains("Recovered cleanly.")
        );

        // Case 2: Pre-tool commentary + tool call -> also retries once so commentary never
        // replaces the compacted conversation summary.
        let commentary_client = ScriptedSummaryClient {
            replies: Mutex::new(vec![
                Ok(crate::responses::Completion {
                    items: vec![assistant("Let me read README.md first."), tool_call.clone()],
                    usage: Usage::default(),
                    response_id: "resp_commentary_tool".into(),
                    truncated: false,
                    paused: false,
                    account: None,
                }),
                Ok(crate::responses::Completion {
                    items: vec![assistant("## Task\nFull summary.")],
                    usage: Usage::default(),
                    response_id: "resp_retry_full".into(),
                    truncated: false,
                    paused: false,
                    account: None,
                }),
            ]),
            seen: Mutex::new(Vec::new()),
        };
        let summarized = summarize(
            &commentary_client,
            Summarize {
                model: "open-weights-model",
                instructions: "sys",
                tools: &tools,
                scratchpad: "",
                input: &[Item::user_text("hi")],
                thread: Some("t-1"),
                previous_items: None,
                web_search: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(commentary_client.seen.lock().unwrap().len(), 2);
        assert_eq!(summarized.call.response_id, "resp_retry_full");
        assert!(
            serde_json::to_string(&summarized.summary.unwrap()[0])
                .unwrap()
                .contains("Full summary.")
        );

        // Case 3: Retry transport failure still preserves the first billed call and returns Err summary.
        let failing_retry = ScriptedSummaryClient {
            replies: Mutex::new(vec![
                Ok(crate::responses::Completion {
                    items: vec![tool_call],
                    usage: Usage {
                        total_tokens: 77,
                        ..Usage::default()
                    },
                    response_id: "resp_first_billed".into(),
                    truncated: false,
                    paused: false,
                    account: None,
                }),
                Err(anyhow!("retry failed")),
            ]),
            seen: Mutex::new(Vec::new()),
        };
        let summarized = summarize(
            &failing_retry,
            Summarize {
                model: "open-weights-model",
                instructions: "sys",
                tools: &tools,
                scratchpad: "",
                input: &[Item::user_text("hi")],
                thread: Some("t-1"),
                previous_items: None,
                web_search: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(summarized.call.response_id, "resp_first_billed");
        assert_eq!(summarized.call.usage.total_tokens, 77);
        assert!(summarized.summary.is_err());
    }
}
