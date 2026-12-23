//! Provider-hosted web search: the model provider runs the search on its
//! servers, so River Pilot only offers the tool, keeps what comes back, and replays
//! it. OpenAI's Responses API takes `{"type": "web_search"}`; Anthropic's
//! Messages API takes a versioned `web_search_*` server tool. Other providers
//! get no tool.

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(test)]
#[path = "hosted_search_tests.rs"]
mod tests;

/// Anthropic's dynamic-filtering version: Claude filters results in code
/// execution before they reach its context.
pub const ANTHROPIC_DYNAMIC: &str = "web_search_20260318";
/// Anthropic's direct version: results go straight into context. The only
/// one eligible for zero data retention, and the only one some models and
/// clouds offer.
pub const ANTHROPIC_DIRECT: &str = "web_search_20250305";
/// OpenAI's request option that returns every URL a search consulted.
pub const OPENAI_SOURCES: &str = "web_search_call.action.sources";
/// The Responses output item and the Messages history item that carry a
/// hosted tool's work. Only the provider that produced one accepts it back,
/// and a Messages block only from the model and endpoint that produced it
/// (`messages::Origin`).
pub const OPENAI_CALL: &str = "web_search_call";
pub const ANTHROPIC_BLOCK: &str = "anthropic_block";
/// Marks a Messages response that stopped with `pause_turn`, so the next
/// request resumes it instead of opening a new user turn.
pub const ANTHROPIC_PAUSE: &str = "anthropic_pause";
const MAX_DOMAINS: usize = 100;

/// The `hosted` table of `web-search-mode.toml`, and what a thread's
/// requests carry while it uses provider-hosted search.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct HostedSearch {
    /// Anthropic: searches per turn.
    pub max_uses: u32,
    /// OpenAI: how much search context the model gets.
    pub context_size: ContextSize,
    /// At most one of the two lists may be set, each up to 100 domains
    /// without a scheme; subdomains are included.
    pub allowed_domains: Vec<String>,
    pub blocked_domains: Vec<String>,
    pub anthropic_tool: AnthropicTool,
    /// Model-name prefixes served under zero data retention. They always get
    /// the direct tool: the API accepts dynamic filtering for them without
    /// error, so nothing else would stop it.
    pub anthropic_direct_models: Vec<String>,
}

impl Default for HostedSearch {
    fn default() -> Self {
        Self {
            max_uses: 5,
            context_size: ContextSize::Medium,
            allowed_domains: Vec::new(),
            blocked_domains: Vec::new(),
            anthropic_tool: AnthropicTool::Auto,
            anthropic_direct_models: vec!["claude-opus-5-5".to_owned()],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ContextSize {
    Low,
    #[default]
    Medium,
    High,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub enum AnthropicTool {
    /// Choose by model and endpoint (`HostedSearch::anthropic_version`).
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "web_search_20260318")]
    Dynamic,
    #[serde(rename = "web_search_20250305")]
    Direct,
}

impl HostedSearch {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.allowed_domains.is_empty() || self.blocked_domains.is_empty(),
            "webSearch takes allowedDomains or blockedDomains, not both"
        );
        for (name, domains) in [
            ("allowedDomains", &self.allowed_domains),
            ("blockedDomains", &self.blocked_domains),
        ] {
            ensure!(
                domains.len() <= MAX_DOMAINS,
                "webSearch.{name} holds at most {MAX_DOMAINS} domains"
            );
            for domain in domains {
                ensure!(
                    !domain.trim().is_empty() && !domain.contains("://") && !domain.contains('/'),
                    "webSearch.{name}: {domain:?} must be a bare domain such as example.com"
                );
            }
        }
        ensure!(self.max_uses > 0, "webSearch.maxUses must be at least 1");
        Ok(())
    }

    /// The Responses API tool definition.
    pub fn openai_tool(&self) -> Value {
        let mut tool = json!({
            "type": "web_search",
            "search_context_size": self.context_size,
        });
        if let Some(filters) = self.domain_filters() {
            tool["filters"] = filters;
        }
        tool
    }

    /// The Messages API server tool definition for `model` at `base_url`.
    pub fn anthropic_tool(&self, model: &str, base_url: &str) -> Value {
        let mut tool = json!({
            "type": self.anthropic_version(model, base_url),
            "name": "web_search",
            "max_uses": self.max_uses,
        });
        if let Some(Value::Object(filters)) = self.domain_filters() {
            tool.as_object_mut().unwrap().extend(filters);
        }
        tool
    }

    /// The Anthropic tool version, decided in order by the forced setting,
    /// zero-data-retention models, clouds that offer only the direct tool,
    /// and the model's version (dynamic filtering needs Claude 4.6 or later).
    pub fn anthropic_version(&self, model: &str, base_url: &str) -> &'static str {
        match self.anthropic_tool {
            AnthropicTool::Dynamic => return ANTHROPIC_DYNAMIC,
            AnthropicTool::Direct => return ANTHROPIC_DIRECT,
            AnthropicTool::Auto => {}
        }
        if self
            .anthropic_direct_models
            .iter()
            .any(|prefix| !prefix.is_empty() && model.starts_with(prefix.as_str()))
        {
            return ANTHROPIC_DIRECT;
        }
        let host = base_url.to_ascii_lowercase();
        if ["aiplatform.googleapis.com", "azure.com"]
            .iter()
            .any(|cloud| host.contains(cloud))
        {
            return ANTHROPIC_DIRECT;
        }
        match claude_version(model) {
            Some(version) if version >= (4, 6) => ANTHROPIC_DYNAMIC,
            _ => ANTHROPIC_DIRECT,
        }
    }

    fn domain_filters(&self) -> Option<Value> {
        if !self.allowed_domains.is_empty() {
            Some(json!({"allowed_domains": self.allowed_domains}))
        } else if !self.blocked_domains.is_empty() {
            Some(json!({"blocked_domains": self.blocked_domains}))
        } else {
            None
        }
    }
}

/// `claude-<family>-<major>[-<minor>][-<date>]` as `(major, minor)`. A
/// date suffix (eight digits) is not a minor version; the older
/// `claude-<major>-<minor>-<family>` names are not parsed.
fn claude_version(model: &str) -> Option<(u32, u32)> {
    let mut parts = model.strip_prefix("claude-")?.split('-');
    let family = parts.next()?;
    if family.is_empty() || family.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let major = parts.next()?.parse().ok()?;
    let minor = parts
        .next()
        .filter(|part| part.len() < 8)
        .and_then(|part| part.parse().ok())
        .unwrap_or(0);
    Some((major, minor))
}

/// Whether an `Item::Other` value is a displayable provider-hosted tool record
/// (matching `river_pilot_core::hosted_search::hosted_tool`). Unknown records
/// and pause markers return `false`.
pub fn is_visible_hosted_tool(other: &Value) -> bool {
    match other["type"].as_str() {
        Some(OPENAI_CALL) => other["id"].as_str().is_some(),
        Some(ANTHROPIC_BLOCK) => {
            let block = &other["block"];
            match block["type"].as_str() {
                Some("server_tool_use") => block["id"].as_str().is_some(),
                Some(kind) if kind.ends_with("_tool_result") => {
                    block["tool_use_id"].as_str().is_some()
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// The function tool a provider-hosted search replaces: River Pilot's own
/// `web_search`. A session can list both; OpenAI and Claude then get only
/// the hosted search, and other providers, and those whose dialect prefers
/// it (`Dialect::prefers_search_tool`), only the function.
pub const REPLACED_TOOL: &str = "web_search";

/// Whether `tools` lists the function the hosted search replaces.
pub fn lists_replaced(tools: &[Value]) -> bool {
    tools.iter().any(|tool| tool["name"] == REPLACED_TOOL)
}

/// `tools` without the function the hosted search replaces.
pub fn without_replaced(tools: &[Value]) -> Vec<Value> {
    tools
        .iter()
        .filter(|tool| tool["name"] != REPLACED_TOOL)
        .cloned()
        .collect()
}

/// Whether a stored `Item::Other` is a hosted tool record.
pub fn is_hosted(other: &Value) -> bool {
    matches!(
        other["type"].as_str(),
        Some(OPENAI_CALL | ANTHROPIC_BLOCK | ANTHROPIC_PAUSE)
    )
}

/// Whether a stored `Item::Other` is a hosted tool record that only
/// `provider` may receive: `"openai"` keeps `web_search_call`, `"anthropic"`
/// keeps its blocks and pause marker.
pub fn belongs_to(other: &Value, provider: &str) -> bool {
    match other["type"].as_str() {
        Some(OPENAI_CALL) => provider == "openai",
        Some(ANTHROPIC_BLOCK | ANTHROPIC_PAUSE) => provider == "anthropic",
        _ => true,
    }
}
