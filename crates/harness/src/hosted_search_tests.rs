use serde_json::json;

use super::*;

const GATEWAY: &str = "https://gateway.example.ts.net/v1";

#[test]
fn zero_data_retention_models_always_get_the_direct_tool() {
    let search = HostedSearch::default();
    for model in ["claude-opus-5-5", "claude-opus-5-5-20261001"] {
        assert_eq!(search.anthropic_version(model, GATEWAY), ANTHROPIC_DIRECT);
    }
    assert_eq!(
        search.anthropic_version("claude-sonnet-5-5", GATEWAY),
        ANTHROPIC_DYNAMIC
    );
}

#[test]
fn models_before_claude_4_6_and_unknown_names_get_the_direct_tool() {
    let search = HostedSearch::default();
    for (model, version) in [
        ("claude-sonnet-4-6", ANTHROPIC_DYNAMIC),
        ("claude-opus-5", ANTHROPIC_DYNAMIC),
        ("claude-haiku-5-5", ANTHROPIC_DYNAMIC),
        ("claude-sonnet-4-5", ANTHROPIC_DIRECT),
        ("claude-haiku-4-5-20251001", ANTHROPIC_DIRECT),
        ("claude-sonnet-4-20250514", ANTHROPIC_DIRECT),
        ("claude-3-5-sonnet-20241022", ANTHROPIC_DIRECT),
        ("claude-mythos-preview", ANTHROPIC_DIRECT),
        ("something-else", ANTHROPIC_DIRECT),
    ] {
        assert_eq!(search.anthropic_version(model, GATEWAY), version, "{model}");
    }
}

#[test]
fn clouds_that_offer_only_the_direct_tool_get_it() {
    let search = HostedSearch::default();
    for base_url in [
        "https://us-east5-aiplatform.googleapis.com/v1/projects/p/locations/us-east5/publishers/anthropic/models",
        "https://example.services.ai.azure.com/anthropic/v1",
    ] {
        assert_eq!(
            search.anthropic_version("claude-sonnet-5-5", base_url),
            ANTHROPIC_DIRECT
        );
    }
}

#[test]
fn a_forced_version_applies_to_every_model() {
    let direct = HostedSearch {
        anthropic_tool: AnthropicTool::Direct,
        ..HostedSearch::default()
    };
    assert_eq!(
        direct.anthropic_version("claude-sonnet-5-5", GATEWAY),
        ANTHROPIC_DIRECT
    );
    let dynamic = HostedSearch {
        anthropic_tool: AnthropicTool::Dynamic,
        ..HostedSearch::default()
    };
    assert_eq!(
        dynamic.anthropic_version("claude-opus-5-5", GATEWAY),
        ANTHROPIC_DYNAMIC
    );
}

#[test]
fn tool_definitions_carry_the_settings() {
    let search = HostedSearch {
        allowed_domains: vec!["rust-lang.org".into()],
        context_size: ContextSize::Low,
        max_uses: 3,
        ..HostedSearch::default()
    };
    assert_eq!(
        search.openai_tool(),
        json!({"type": "web_search", "search_context_size": "low", "filters": {"allowed_domains": ["rust-lang.org"]}})
    );
    assert_eq!(
        search.anthropic_tool("claude-sonnet-5-5", GATEWAY),
        json!({"type": ANTHROPIC_DYNAMIC, "name": "web_search", "max_uses": 3, "allowed_domains": ["rust-lang.org"]})
    );
    let plain = HostedSearch::default();
    assert!(plain.openai_tool().get("filters").is_none());
    assert!(
        plain
            .anthropic_tool("claude-opus-5-5", GATEWAY)
            .get("blocked_domains")
            .is_none()
    );
}

#[test]
fn settings_round_trip_and_validate() {
    let parsed: HostedSearch = serde_json::from_value(json!({
        "anthropicTool": "web_search_20250305",
        "blockedDomains": ["example.com"],
    }))
    .unwrap();
    assert_eq!(parsed.anthropic_tool, AnthropicTool::Direct);
    assert_eq!(parsed.anthropic_direct_models, vec!["claude-opus-5-5"]);
    assert!(parsed.validate().is_ok());

    let both = HostedSearch {
        allowed_domains: vec!["a.com".into()],
        blocked_domains: vec!["b.com".into()],
        ..HostedSearch::default()
    };
    assert!(both.validate().is_err());
    let scheme = HostedSearch {
        allowed_domains: vec!["https://a.com".into()],
        ..HostedSearch::default()
    };
    assert!(scheme.validate().is_err());
    let many = HostedSearch {
        allowed_domains: (0..101).map(|i| format!("d{i}.com")).collect(),
        ..HostedSearch::default()
    };
    assert!(many.validate().is_err());
}

#[test]
fn hosted_records_go_only_to_their_provider() {
    let call = json!({"type": OPENAI_CALL, "id": "ws_1"});
    let block = json!({"type": ANTHROPIC_BLOCK, "block": {"type": "server_tool_use"}});
    assert!(belongs_to(&call, "openai") && !belongs_to(&call, "anthropic"));
    assert!(belongs_to(&block, "anthropic") && !belongs_to(&block, "openai"));
    assert!(belongs_to(&json!({"type": "something"}), "openai"));
}
