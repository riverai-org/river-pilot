use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum Item {
    Message(Message),
    Reasoning(Reasoning),
    FunctionCall(FunctionCall),
    FunctionCallOutput(FunctionCallOutput),
    Other(Value),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Message {
    #[serde(rename = "type")]
    pub kind: MessageTag,
    pub role: Role,
    pub content: Vec<Content>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_step: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum MessageTag {
    Message,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    Developer,
    System,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Content {
    InputText {
        text: String,
        /// Set once when the item is created and persisted with it, so
        /// replay sends the same bytes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_cache_breakpoint: Option<Value>,
    },
    InputImage {
        image_url: String,
    },
    OutputText {
        text: String,
        /// Citations the provider attached, kept for display. OpenAI's
        /// `url_citation` annotations are stored as received; Anthropic's
        /// citations are converted to that shape.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        annotations: Vec<Value>,
    },
    #[serde(other)]
    Other,
}

impl Content {
    pub fn output_text(text: impl Into<String>) -> Self {
        Self::OutputText {
            text: text.into(),
            annotations: Vec::new(),
        }
    }

    pub fn input_text(text: impl Into<String>) -> Self {
        Self::InputText {
            text: text.into(),
            prompt_cache_breakpoint: None,
        }
    }
}

/// `bytes` of type `media_type` as a `data:` URL, the form an image takes in a model request.
pub fn data_url(media_type: &str, bytes: &[u8]) -> String {
    use base64::Engine as _;
    format!(
        "data:{media_type};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Reasoning {
    #[serde(rename = "type")]
    pub kind: ReasoningTag,
    pub id: String,
    #[serde(default)]
    pub summary: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_step: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ReasoningSource>,
}

/// Where a reasoning item can be sent back: the wire APIs whose reasoning
/// format is their own (Messages thinking blocks, Interactions thoughts),
/// or the scope a Responses or Chat Completions provider's dialect names
/// (`Dialect::reasoning_scope`). Stored as one string.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ReasoningSource {
    Anthropic,
    Gemini,
    Scope(String),
}

impl ReasoningSource {
    /// The scope reasoning from before scopes were recorded belongs to.
    pub const LEGACY_SCOPE: &str = "openai";

    pub fn scope(scope: impl Into<String>) -> Self {
        Self::Scope(scope.into())
    }

    /// Whether `scope` is a wire API's own name, which a dialect's scope
    /// cannot take: it would read back as that wire API's reasoning.
    pub fn reserved(scope: &str) -> bool {
        matches!(scope, "anthropic" | "gemini")
    }

    fn as_str(&self) -> &str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Scope(scope) => scope,
        }
    }
}

impl Serialize for ReasoningSource {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ReasoningSource {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match String::deserialize(deserializer)?.as_str() {
            "anthropic" => Self::Anthropic,
            "gemini" => Self::Gemini,
            scope => Self::Scope(scope.to_owned()),
        })
    }
}

impl Reasoning {
    /// The visible reasoning: the summary, or the plaintext reasoning when a
    /// provider returns no summary.
    pub fn text(&self) -> String {
        let parts = if self.summary.is_empty() {
            &self.content
        } else {
            &self.summary
        };
        parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn source(&self) -> ReasoningSource {
        self.source.clone().unwrap_or_else(|| {
            if self.id.starts_with(crate::interactions::ITEM_PREFIX) {
                ReasoningSource::Gemini
            } else if self.id.contains(':') {
                ReasoningSource::Anthropic
            } else {
                ReasoningSource::scope(ReasoningSource::LEGACY_SCOPE)
            }
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningTag {
    Reasoning,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct FunctionCall {
    #[serde(rename = "type")]
    pub kind: FunctionCallTag,
    pub call_id: String,
    pub name: String,
    pub arguments: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_step: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl FunctionCall {
    /// Names the call the way the model issued it, so a result delivered
    /// long after the call can be matched without recalling an opaque id.
    pub fn label(&self) -> String {
        const MAX_ARGUMENT_CHARS: usize = 160;
        let mut arguments: String = self.arguments.chars().take(MAX_ARGUMENT_CHARS).collect();
        if arguments.len() < self.arguments.len() {
            arguments.push('…');
        }
        format!("`{}` call {} {arguments}", self.name, self.call_id)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum FunctionCallTag {
    FunctionCall,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct FunctionCallOutput {
    #[serde(rename = "type")]
    pub kind: FunctionCallOutputTag,
    pub call_id: String,
    pub output: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<String>,
    /// How a shell command ended. Absent for other tools, for a command that a
    /// signal or the timeout ended, and for items stored before this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

impl FunctionCallOutput {
    /// A result for a call whose slot already holds the running placeholder
    /// the model saw. It travels as text after that slot.
    pub fn late_text(&self, call: Option<&FunctionCall>) -> String {
        let label = call.map_or_else(|| format!("call {}", self.call_id), FunctionCall::label);
        format!("Result of {label}:\n{}", self.output)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum FunctionCallOutputTag {
    FunctionCallOutput,
}

impl Item {
    pub fn user_text(text: impl Into<String>) -> Self {
        Self::Message(Message {
            kind: MessageTag::Message,
            role: Role::User,
            content: vec![Content::input_text(text)],
            phase: None,
            native_step: None,
            id: None,
        })
    }

    pub fn user(content: Vec<Content>) -> Self {
        Self::Message(Message {
            kind: MessageTag::Message,
            role: Role::User,
            content,
            phase: None,
            native_step: None,
            id: None,
        })
    }

    pub fn developer_text(text: impl Into<String>) -> Self {
        Self::Message(Message {
            kind: MessageTag::Message,
            role: Role::Developer,
            content: vec![Content::input_text(text)],
            phase: None,
            native_step: None,
            id: None,
        })
    }

    /// A developer message the host appends as context, marked as an
    /// explicit OpenAI cache breakpoint. OpenAI's implicit breakpoint sits
    /// at the latest user message, so without the mark a request ending on
    /// this item would not cache its own tail.
    pub fn developer_breakpoint_text(text: impl Into<String>) -> Self {
        Self::Message(Message {
            kind: MessageTag::Message,
            role: Role::Developer,
            content: vec![Content::InputText {
                text: text.into(),
                prompt_cache_breakpoint: Some(serde_json::json!({"mode": "explicit"})),
            }],
            phase: None,
            native_step: None,
            id: None,
        })
    }

    pub fn is_cache_breakpoint(&self) -> bool {
        matches!(self, Self::Message(message) if message.content.iter().any(|part| matches!(
            part,
            Content::InputText { prompt_cache_breakpoint: Some(_), .. }
        )))
    }

    pub fn clear_cache_breakpoint(&mut self) {
        if let Self::Message(message) = self {
            for part in &mut message.content {
                if let Content::InputText {
                    prompt_cache_breakpoint,
                    ..
                } = part
                {
                    *prompt_cache_breakpoint = None;
                }
            }
        }
    }

    pub fn function_call_output(call_id: impl Into<String>, output: impl Into<String>) -> Self {
        Self::tool_output(call_id, output, false)
    }

    pub fn tool_output(
        call_id: impl Into<String>,
        output: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self::FunctionCallOutput(FunctionCallOutput {
            kind: FunctionCallOutputTag::FunctionCallOutput,
            call_id: call_id.into(),
            output: output.into(),
            is_error,
            capture: None,
            exit_code: None,
        })
    }

    pub fn assistant_text(&self) -> Option<String> {
        let Self::Message(message) = self else {
            return None;
        };
        if message.role != Role::Assistant {
            return None;
        }
        Some(
            message
                .content
                .iter()
                .filter_map(|part| match part {
                    Content::OutputText { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(""),
        )
    }

    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Message(m) => match m.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Developer => "developer",
                Role::System => "system",
            },
            Self::Reasoning(_) => "reasoning",
            Self::FunctionCall(_) => "function_call",
            Self::FunctionCallOutput(_) => "function_call_output",
            Self::Other(_) => "other",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn message_phase_survives_history_and_request_serialization() {
        for phase in [
            None,
            Some("commentary"),
            Some("final_answer"),
            Some("future_phase"),
        ] {
            let mut wire = json!({
                "type": "message",
                "id": "msg_1",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "reply"}],
            });
            if let Some(phase) = phase {
                wire["phase"] = json!(phase);
            }
            let item: Item = serde_json::from_value(wire.clone()).unwrap();
            let Item::Message(message) = &item else {
                panic!("response message must remain typed");
            };
            assert_eq!(message.phase.as_deref(), phase);
            let history = serde_json::to_string(&vec![item]).unwrap();
            let restored: Vec<Item> = serde_json::from_str(&history).unwrap();
            assert_eq!(
                serde_json::to_value(&restored).unwrap(),
                json!([wire.clone()])
            );
            let request = crate::responses::Request {
                model: "test-model".into(),
                instructions: String::new(),
                input: restored,
                tools: vec![],
                effort: None,
                thread: None,
                tools_read_only: false,
                force_tools_none: false,
                web_search: None,
            };
            let mut sent = wire.clone();
            sent.as_object_mut().unwrap().remove("id");
            assert_eq!(request.body()["input"], json!([sent]));
        }
    }

    #[test]
    fn round_trips_response_output_items() {
        let items = json!([
            {"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"thinking"}],"encrypted_content":"abc"},
            {"type":"message","id":"msg_1","role":"assistant","content":[{"type":"output_text","text":"hi"}]},
            {"type":"function_call","id":"fc_1","call_id":"call_1","name":"bash","arguments":"{}"},
            {"type":"function_call_output","call_id":"call_1","output":"ok"},
            {"type":"web_search_call","id":"ws_1","status":"completed"},
        ]);
        let parsed: Vec<Item> = serde_json::from_value(items.clone()).unwrap();
        assert!(matches!(parsed[0], Item::Reasoning(_)));
        assert_eq!(parsed[1].assistant_text().as_deref(), Some("hi"));
        assert!(matches!(parsed[2], Item::FunctionCall(_)));
        assert!(matches!(parsed[3], Item::FunctionCallOutput(_)));
        assert!(matches!(parsed[4], Item::Other(_)));
        assert_eq!(serde_json::to_value(&parsed).unwrap(), items);
        let Item::Reasoning(reasoning) = &parsed[0] else {
            unreachable!()
        };
        assert_eq!(reasoning.source(), ReasoningSource::scope("openai"));
        assert!(reasoning.source.is_none() && reasoning.native_step.is_none());
        let Item::Message(message) = &parsed[1] else {
            unreachable!()
        };
        assert!(message.native_step.is_none());
        let Item::FunctionCall(call) = &parsed[2] else {
            unreachable!()
        };
        assert!(call.native_step.is_none());
        let Item::FunctionCallOutput(output) = &parsed[3] else {
            unreachable!()
        };
        assert!(!output.is_error);
        assert_eq!(output.exit_code, None);
    }
}
