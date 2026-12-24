//! How a provider's server reads the request body beyond its wire API's
//! common shape. Every difference between servers that speak the same wire
//! API is a flag here, set by the provider's data, so the clients never
//! branch on who runs the server.

use serde::{Deserialize, Serialize};

/// Serialization flags for one provider, or for the models a provider lists
/// under one owner.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Dialect {
    /// Reasoning this server returns is tagged with this scope, and only
    /// reasoning of the same scope is sent back to it: an encrypted or
    /// signed reasoning item is valid only where it was made. Empty means
    /// the provider's own id.
    pub reasoning_scope: String,
    /// Send reasoning's plaintext `content` back, for a server that keeps no
    /// encrypted reasoning of its own.
    pub reasoning_text: bool,
    /// How a tool result that arrives after the model saw its running
    /// placeholder is sent.
    pub late_tool_outputs: LateToolOutputs,
    /// Mark an assistant message that precedes a tool call as
    /// `phase: "commentary"`, and give a user message that follows bare
    /// reasoning an empty assistant message first.
    pub message_phases: bool,
    /// A fixed `prompt_cache_key` for every thread. Unset sends the
    /// thread's id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_key: Option<String>,
    /// Send `prompt_cache_key` on Chat Completions too (the fixed
    /// `cache_key`, else the thread's id), for a server that routes one
    /// conversation's requests to the replica holding its cache by that
    /// field. Responses always sends one. Off by default: the field is not
    /// in every Chat Completions server's schema, and a strict server
    /// refuses a field it does not know.
    ///
    /// Never read from or written to a provider's configuration: the preset
    /// that made the provider sets it (`Provider::dialect_for` in
    /// river-pilot-core). So a provider saved before its preset set it gets it
    /// too, and a configuration this build saves still loads in an older
    /// one, whose dialect refuses a key it does not know.
    #[serde(skip)]
    pub chat_cache_key: bool,
    /// The header a service marks a 503 it may be sent again after with.
    /// When set, a 503 without it keeps the answered-retry budget rather than
    /// being waited out as an outage (`repeatable`). Unset, every 503 before
    /// an answer is. Set by the preset, never saved, as `chat_cache_key` is.
    #[serde(skip)]
    pub repeatable_header: Option<String>,
    /// Chat with structured reasoning replay and unified reasoning effort.
    /// Set by the preset only for requests to its own endpoint.
    #[serde(skip)]
    pub open_router: bool,
    /// Keep explicit `prompt_cache_breakpoint` marks on input text.
    pub cache_breakpoints: bool,
    /// Send `url_citation` annotations with text offsets back on assistant
    /// messages.
    pub annotations: bool,
    /// Offer the wire API's provider-hosted web search tool while hosted
    /// search is on, in place of River Pilot's own `web_search` function.
    pub hosted_search: bool,
    /// The reasoning efforts the models take, lowest first. Empty sends no
    /// effort.
    pub efforts: Vec<String>,
    /// A response header a refusal carries when the account's quota is
    /// spent, so the refusal is final rather than a rate limit to wait out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_header: Option<String>,
    /// Further `anthropic-beta` flags a Messages server needs, joined into
    /// that header on every request and model listing: for example the flag
    /// a server wants before it takes an OAuth bearer token.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub betas: Vec<String>,
    /// Phrases a refusal's `error.message` holds, in any case, when the
    /// account's paid usage is spent or not enabled, which waiting does not
    /// fix: such a refusal is final, and Needs you shows the server's own
    /// message, which says what to do (`responses::usage_refusal`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub usage_refusals: Vec<String>,
    /// SSE comment frames (`:...`) on Responses and Chat Completions streams
    /// count as progress keepalives that extend `idle_timeout` up to the
    /// request's silence cap (`max(first_byte_timeout, first_event_timeout,
    /// thinking_timeout, idle_timeout)`).
    ///
    /// Never read from or written to a provider's configuration: the preset
    /// that made the provider sets it (`Provider::dialect_for` in
    /// river-pilot-core), so saved configs stay compatible with older builds
    /// whose dialect rejects unknown keys.
    #[serde(skip)]
    pub progress_keepalives: bool,
    /// Keep `"tool_choice": "auto"` on read-only compaction summary requests
    /// (`Request::tools_read_only`) when the server would otherwise alter or
    /// drop its rendered tool-declaration prefix for `"none"`, invalidating
    /// the cached prompt prefix. Compaction still prompts for a text summary
    /// only and retries once with forced `"none"` if the model emits tool
    /// calls instead.
    ///
    /// Never read from or written to a provider's configuration: the preset
    /// that made the provider sets it (`Provider::dialect_for` in
    /// river-pilot-core), so existing saved providers receive it on upgrade
    /// and saved configs stay compatible with older builds whose dialect
    /// rejects unknown keys.
    #[serde(skip)]
    pub preserve_tool_choice_on_compaction: bool,
    /// Send `Role::Developer` and `Role::System` messages inside Responses
    /// `input` with `"role": "user"`, matching Chat Completions
    /// (`chat::messages`). Servers whose chat template coalesces
    /// mid-conversation `developer`/`system` messages into the leading system
    /// block would otherwise hoist durable updates (workspace, scratchpad,
    /// thread instructions) ahead of the tool declarations and invalidate the
    /// cached prompt prefix.
    ///
    /// Never read from or written to a provider's configuration: the preset
    /// that made the provider sets it (`Provider::dialect_for` in
    /// river-pilot-core), so existing saved providers receive it on upgrade
    /// and saved configs stay compatible with older builds whose dialect
    /// rejects unknown keys.
    #[serde(skip)]
    pub inline_developer_as_user: bool,
    /// Keep River Pilot's own `web_search` function in place of the hosted
    /// search while a request lists both, for a service that does not run the
    /// hosted one for every account.
    ///
    /// Never read from or written to a provider's configuration: the preset
    /// that made the provider sets it (`Provider::dialect_for` in
    /// river-pilot-core), as it does `inline_developer_as_user`.
    #[serde(skip)]
    pub prefers_search_tool: bool,
    /// The most bytes a request's body may have, where the service says so.
    /// A larger one is not sent: it ends as `RequestError::OverSizeLimit`,
    /// and the coordinator shortens the thread as it does after a 413.
    ///
    /// Never read from or written to a provider's configuration: the route
    /// sets it (`Catalog::max_request_bytes` in river-pilot-core).
    #[serde(skip)]
    pub max_request_bytes: Option<u64>,
}

/// Where a late tool result goes.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum LateToolOutputs {
    /// In a user message after the call's slot.
    #[default]
    User,
    /// As a second tool output for the same call.
    Tool,
}

impl Dialect {
    /// Whether a 503 with `headers` may be waited out as an outage: unless
    /// this dialect names the header its service marks such a 503 with
    /// (`repeatable_header`), and the 503 lacks it.
    pub fn repeatable(&self, headers: &reqwest::header::HeaderMap) -> bool {
        self.repeatable_header
            .as_deref()
            .is_none_or(|name| headers.contains_key(name))
    }

    /// Every flag a Responses server may read turned on, with the reasoning
    /// scope reasoning had before scopes were recorded: what fixtures and
    /// tests send to a server that takes everything.
    pub fn full() -> Self {
        Self {
            cache_breakpoints: true,
            annotations: true,
            hosted_search: true,
            ..Self::default()
        }
    }

    /// The effort to send for `requested`: itself when the models take it,
    /// else `high` or the highest they take; none when they take none.
    pub fn effort(&self, requested: Option<&str>) -> Option<String> {
        let requested = requested.filter(|effort| !effort.is_empty())?;
        if self.efforts.is_empty() {
            return None;
        }
        if self.efforts.iter().any(|effort| effort == requested) {
            return Some(requested.to_owned());
        }
        self.efforts
            .iter()
            .find(|effort| *effort == "high")
            .or_else(|| self.efforts.last())
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn efforts_fall_back_to_high_or_the_highest_offered() {
        let dialect = Dialect {
            efforts: vec!["low".into(), "medium".into(), "high".into()],
            ..Dialect::default()
        };
        assert_eq!(dialect.effort(Some("low")).as_deref(), Some("low"));
        assert_eq!(dialect.effort(Some("xhigh")).as_deref(), Some("high"));
        assert_eq!(dialect.effort(None), None);
        assert_eq!(dialect.effort(Some("")), None);
        let capped = Dialect {
            efforts: vec!["minimal".into(), "low".into()],
            ..Dialect::default()
        };
        assert_eq!(capped.effort(Some("max")).as_deref(), Some("low"));
        assert_eq!(Dialect::default().effort(Some("high")), None);
    }
}
