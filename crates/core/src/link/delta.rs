//! Streaming items as appended text. A running assistant or reasoning item
//! is broadcast whole every frame; on the data connection the daemon sends
//! only what was appended since the copy the client last received
//! (`Encoder`), and the client rebuilds the whole item from its copy
//! (`Decoder`) before anything above the link sees it.
//!
//! Both ends keep one base per `(thread, item)` and apply the same rule, in
//! the same order, to every frame on the connection: a running assistant or
//! reasoning item sets the base; a finished copy whose text extends the
//! base travels as a delta and becomes the base; any other copy, a retry
//! discarding the item, or a thread status other than `running` drops it.
//! A running copy travels as a delta only when everything but its text is
//! unchanged; otherwise it travels whole. A decoder lives exactly as long
//! as its data connection.

use std::collections::HashMap;

use anyhow::{Context, Result};
use serde_json::{Value, json};

/// A delta the encoder chose instead of a whole frame.
#[derive(Debug)]
pub struct Delta {
    pub thread: String,
    pub item: String,
    pub from: u64,
    pub append: String,
    /// For a copy that ends the stream: its whole payload with an empty
    /// `item.text`, which the decoder fills in.
    pub done: Option<Box<serde_json::value::RawValue>>,
    /// The item's `rev` for an intermediate append.
    pub rev: Option<u64>,
    /// The frame's `emitSeq` for an intermediate append.
    pub emit_seq: Option<u64>,
}

/// The daemon's half: the text each streaming item had in the last frame
/// sent on one data connection.
#[derive(Default)]
pub struct Encoder {
    /// Each item's text, and its payload with streaming-volatile fields blanked.
    bases: HashMap<(String, String), (String, Value)>,
    /// Whether the far end negotiated `DELTA_REV` (so intermediate deltas may
    /// carry advancing `item.rev` and `emitSeq` fields). When `false`,
    /// `item.rev` remains in the base comparison so older `LINK_LEVEL = 2`
    /// clients always receive full frames when `item.rev` advances.
    carry_rev: bool,
    /// Whether the far end negotiated `DELTA_TOOL` (so running `"tool"` items
    /// may be delta-encoded when their `item.text` appends).
    delta_tool: bool,
}

impl Encoder {
    /// Creates an encoder configured for whether the peer negotiated `DELTA_REV`
    /// and `DELTA_TOOL`.
    pub fn new(carry_rev: bool, delta_tool: bool) -> Self {
        Self {
            bases: HashMap::new(),
            carry_rev,
            delta_tool,
        }
    }

    /// Creates an encoder configured for whether the peer negotiated `DELTA_REV`.
    pub fn with_rev(carry_rev: bool) -> Self {
        Self::new(carry_rev, false)
    }

    /// Applies a `river-pilot-event` payload about to be sent; returns the delta
    /// to send in its place when it streams an item whose text extends the
    /// base.
    pub fn encode(&mut self, payload: &str) -> Option<Delta> {
        let mut value: Value = serde_json::from_str(payload).ok()?;
        let kind = value.get("kind").and_then(Value::as_str)?;
        let thread = value
            .get("threadId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match kind {
            "item" => {
                let item = value.get("item")?.as_object()?;
                let item_id = item.get("id").and_then(Value::as_str)?.to_owned();
                let item_kind = item.get("kind").and_then(Value::as_str).unwrap_or_default();
                let state = item
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let text = item
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let rev = self
                    .carry_rev
                    .then(|| item.get("rev").and_then(Value::as_u64))
                    .flatten();
                let emit_seq = self
                    .carry_rev
                    .then(|| value.get("emitSeq").and_then(Value::as_u64))
                    .flatten();
                let key = (thread.to_owned(), item_id);
                let streamable = matches!(item_kind, "assistant" | "reasoning")
                    || (self.delta_tool && item_kind == "tool");
                if state == "running" && streamable {
                    let rest = blanked_running(&value, self.carry_rev);
                    let (base, base_rest) = self
                        .bases
                        .insert(key.clone(), (text.clone(), rest.clone()))?;
                    if base_rest != rest {
                        return None;
                    }
                    let append = text.strip_prefix(base.as_str())?;
                    Some(Delta {
                        from: base.len() as u64,
                        append: append.to_owned(),
                        thread: key.0,
                        item: key.1,
                        done: None,
                        rev,
                        emit_seq,
                    })
                } else {
                    let (base, _) = self.bases.remove(&key)?;
                    let append = text.strip_prefix(base.as_str())?;
                    let rest = blanked_running(&value, self.carry_rev);
                    self.bases.insert(key.clone(), (text.clone(), rest));
                    value["item"]["text"] = json!("");
                    Some(Delta {
                        from: base.len() as u64,
                        append: append.to_owned(),
                        thread: key.0,
                        item: key.1,
                        done: Some(serde_json::value::to_raw_value(&value).ok()?),
                        rev: None,
                        emit_seq: None,
                    })
                }
            }
            "retry" => {
                if let Some(discarded) = value.get("discarded").and_then(Value::as_array) {
                    for item in discarded.iter().filter_map(Value::as_str) {
                        self.bases.remove(&(thread.to_owned(), item.to_owned()));
                    }
                }
                None
            }
            "status" if value.get("status").and_then(Value::as_str) != Some("running") => {
                self.bases.retain(|(owner, _), _| owner != thread);
                None
            }
            _ => None,
        }
    }

    pub fn clear(&mut self) {
        self.bases.clear();
    }

    pub fn len(&self) -> usize {
        self.bases.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bases.is_empty()
    }
}

/// `value` with `item.text` and `emitSeq` normalized (and `item.rev` normalized
/// when `carry_rev` is negotiated) so consecutive streaming chunks compare equal
/// when only appended text and negotiated counters changed.
fn blanked_running(value: &Value, carry_rev: bool) -> Value {
    let mut normalized = value.clone();
    if let Some(object) = normalized.as_object_mut() {
        object.remove("emitSeq");
        if let Some(item) = object.get_mut("item").and_then(Value::as_object_mut) {
            item.insert("text".to_owned(), json!(""));
            if carry_rev {
                item.remove("rev");
            }
        }
    }
    normalized
}

/// The client's half: the last whole payload of each streaming item.
#[derive(Default)]
pub struct Decoder {
    bases: HashMap<(String, String), Value>,
}

impl Decoder {
    /// Applies a received `river-pilot-event` payload.
    pub fn event(&mut self, payload: &Value) {
        let Some(kind) = payload.get("kind").and_then(Value::as_str) else {
            return;
        };
        let thread = payload
            .get("threadId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match kind {
            "item" => {
                let Some(item) = payload.get("item").and_then(Value::as_object) else {
                    return;
                };
                let item_id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let item_kind = item.get("kind").and_then(Value::as_str).unwrap_or_default();
                let state = item
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let key = (thread.to_owned(), item_id);
                if state == "running" && matches!(item_kind, "assistant" | "reasoning" | "tool") {
                    self.bases.insert(key, payload.clone());
                } else {
                    self.bases.remove(&key);
                }
            }
            "retry" => {
                if let Some(discarded) = payload.get("discarded").and_then(Value::as_array) {
                    for item in discarded.iter().filter_map(Value::as_str) {
                        self.bases.remove(&(thread.to_owned(), item.to_owned()));
                    }
                }
            }
            "status" if payload.get("status").and_then(Value::as_str) != Some("running") => {
                self.bases.retain(|(owner, _), _| owner != thread);
            }
            _ => {}
        }
    }

    /// The whole `river-pilot-event` payload `delta` stands for. Fails when this
    /// connection holds no copy of the item at `from` bytes, which the
    /// shared rule makes impossible unless the two ends disagree.
    pub fn delta(&mut self, delta: Delta) -> Result<Value> {
        let key = (delta.thread, delta.item);
        let base = self
            .bases
            .get_mut(&key)
            .with_context(|| format!("no copy of item {key:?} to extend"))?;
        let text = base["item"]["text"].as_str().unwrap_or_default();
        anyhow::ensure!(
            text.len() as u64 == delta.from,
            "item {key:?} has {} bytes here, and the delta extends {}",
            text.len(),
            delta.from
        );
        let text = format!("{text}{}", delta.append);
        let Some(done) = delta.done else {
            base["item"]["text"] = json!(text);
            if let Some(rev) = delta.rev {
                base["item"]["rev"] = json!(rev);
            }
            if let Some(emit_seq) = delta.emit_seq {
                base["emitSeq"] = json!(emit_seq);
            }
            return Ok(base.clone());
        };
        let mut payload: Value = serde_json::from_str(done.get())?;
        payload["item"]["text"] = json!(text);
        *base = payload.clone();
        Ok(payload)
    }

    pub fn clear(&mut self) {
        self.bases.clear();
    }

    pub fn len(&self) -> usize {
        self.bases.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bases.is_empty()
    }
}
