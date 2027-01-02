use serde_json::{Value, json};

use crate::{
    action::AgentAction,
    plans::{CreatePlan, DelegatePlan, UpdatePlan},
    warps::WarpOp,
};

use crate::tools::{
    INTERACTIVE_PAGE, RECORD_INSTRUCTIONS, STYLE_THREAD, STYLE_WARP, definitions, optional_skills,
    own_timeout, specs,
};

#[test]
fn title_accepting_tools_enforce_the_character_limit() {
    let parse = |tool, title: &str| -> Result<Value, serde_json::Error> {
        match tool {
            "warp" => serde_json::from_value::<WarpOp>(
                json!({"op":"spawn","title":title,"prompt":"Task details"}),
            )
            .map(|op| match op {
                WarpOp::Spawn { title, .. } => json!(title),
                _ => panic!("expected spawn"),
            }),
            "ui" => {
                serde_json::from_value::<AgentAction>(json!({"action":"set_title","title":title}))
                    .map(|action| match action {
                        AgentAction::SetTitle { title } => json!(title),
                        _ => panic!("expected set_title"),
                    })
            }
            "create_plan" => serde_json::from_value::<CreatePlan>(
                json!({"name":title,"overview":"Details","plan":"Steps"}),
            )
            .map(|plan| json!(plan.name)),
            "update_plan" => {
                serde_json::from_value::<UpdatePlan>(json!({"id":"plan","revision":1,"name":title}))
                    .map(|plan| json!(plan.name))
            }
            "delegate" => serde_json::from_value::<DelegatePlan>(
                json!({"plan":"plan","revision":1,"title":title,"prompt":"Task details"}),
            )
            .map(|plan| json!(plan.title)),
            _ => panic!("unknown tool"),
        }
    };
    for tool in ["warp", "ui", "create_plan", "update_plan", "delegate"] {
        for character in ["a", "界", "🦀"] {
            for length in [39, 40, 41] {
                let title = character.repeat(length);
                let result = parse(tool, &title);
                if length <= 40 {
                    assert_eq!(result.unwrap(), json!(title), "{tool}");
                } else {
                    assert_eq!(
                        result.unwrap_err().to_string(),
                        "title is 41 chars; keep thread titles to ≤40 (a name, not a brief — put details in the prompt)",
                        "{tool}",
                    );
                }
            }
        }
        let title = "Worker: complete the implementation and all required validation";
        assert_eq!(
            parse(tool, title).unwrap_err().to_string(),
            format!(
                "title is {} chars; keep thread titles to ≤40 (a name, not a brief — put details in the prompt)",
                title.chars().count()
            ),
            "{tool}",
        );
    }
}

#[test]
fn every_tool_schema_is_an_object_at_the_top_level() {
    for spec in specs(
        true,
        true,
        crate::memory::Participation {
            consume: true,
            capture: true,
        },
        true,
        true,
    ) {
        assert_eq!(
            spec.parameters["type"], "object",
            "{}: the Messages API rejects input_schema without type object: {}",
            spec.name, spec.parameters
        );
    }
}

/// The problems in `schema`, at any depth, that a model would have to resolve
/// or could read as an invitation to send `null`.
fn schema_problems(schema: &Value, at: &str, problems: &mut Vec<String>) {
    match schema {
        Value::Object(object) => {
            for key in ["$defs", "definitions", "$ref", "nullable"] {
                if object.contains_key(key) {
                    problems.push(format!("{at}: {key}"));
                }
            }
            let null = json!("null");
            let offers_null = match object.get("type") {
                Some(Value::Array(types)) => types.contains(&null),
                Some(one) => *one == null,
                None => false,
            };
            let enum_null = object
                .get("enum")
                .and_then(Value::as_array)
                .is_some_and(|values| values.contains(&Value::Null));
            if offers_null || enum_null || object.get("default") == Some(&Value::Null) {
                problems.push(format!("{at}: null"));
            }
            let properties = object.get("properties").and_then(Value::as_object);
            for key in object
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let key = key.as_str().unwrap_or_default();
                if !properties.is_some_and(|properties| properties.contains_key(key)) {
                    problems.push(format!("{at}: required {key} is not a property"));
                }
            }
            for (key, value) in object {
                schema_problems(value, &format!("{at}.{key}"), problems);
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                schema_problems(item, &format!("{at}[{index}]"), problems);
            }
        }
        _ => {}
    }
}

#[test]
fn every_tool_schema_is_inline_and_never_offers_null() {
    let mut problems = Vec::new();
    for spec in specs(
        true,
        true,
        crate::memory::Participation {
            consume: true,
            capture: true,
        },
        true,
        true,
    ) {
        schema_problems(&spec.parameters, &spec.name, &mut problems);
        if spec.parameters.get("description").is_some() {
            problems.push(format!("{}: a doc comment as its description", spec.name));
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

#[test]
fn a_field_several_operations_share_keeps_every_operations_description() {
    // `schema` merges a tagged enum's variants into one object, keeping one
    // schema per field name, and asserts that no variant's description of a
    // shared field is replaced by another's.
    for definition in definitions() {
        (definition.schema)();
    }
}

#[test]
fn the_ui_tool_schema_is_flat_with_an_enumerated_action() {
    let ui = specs(
        false,
        false,
        crate::memory::Participation::NONE,
        false,
        false,
    )
    .into_iter()
    .find(|spec| spec.name == "ui")
    .unwrap();
    assert!(ui.parameters.get("oneOf").is_none(), "{}", ui.parameters);
    assert_eq!(ui.parameters["required"], json!(["action"]));
    assert!(ui.parameters["properties"].get("mode").is_none());
}

#[test]
fn tagged_enum_tool_schemas_put_their_discriminator_first() {
    let mut probe = serde_json::Map::new();
    probe.insert("z".into(), json!(1));
    probe.insert("a".into(), json!(2));
    let preserves_order = probe.keys().next().map(String::as_str) == Some("z");

    let mut tagged = vec![
        ("warp", "op"),
        ("board", "op"),
        ("watch", "op"),
        ("daily", "op"),
        ("simulator", "action"),
        ("ui", "action"),
        ("answer_question", "action"),
    ];
    if cfg!(river_pilot_chatgpt_sign_in) {
        tagged.push(("chatgpt", "action"));
    }

    for (name, tag) in tagged {
        let definition = definitions()
            .find(|definition| definition.name == name)
            .unwrap_or_else(|| panic!("missing tool definition {name}"));
        let schema = (definition.schema)();
        assert_eq!(schema["required"], json!([tag]), "{name}: {schema}");
        let properties = schema["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("{name}: missing properties"));
        assert!(properties.contains_key(tag), "{name}: missing {tag}");
        if preserves_order {
            assert_eq!(
                properties.keys().next().map(String::as_str),
                Some(tag),
                "{name}: discriminator {tag} must be first in properties: {:?}",
                properties.keys().collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn warp_styling_alone_adds_the_style_tool_and_its_skill() {
    let off: Vec<String> = specs(
        false,
        false,
        crate::memory::Participation::NONE,
        false,
        false,
    )
    .into_iter()
    .map(|spec| spec.name)
    .collect();
    let on: Vec<String> = specs(
        true,
        false,
        crate::memory::Participation::NONE,
        false,
        false,
    )
    .into_iter()
    .map(|spec| spec.name)
    .collect();
    assert!(
        !off.iter()
            .any(|name| name == STYLE_WARP || name == STYLE_THREAD),
        "{off:?}"
    );
    assert_eq!(
        on.iter()
            .filter(|name| !off.contains(name))
            .collect::<Vec<_>>(),
        [STYLE_WARP, STYLE_THREAD]
    );
    let mut config = crate::config::Config::default();
    assert!(optional_skills(&config).is_empty());
    config.warp_styling = true;
    let enabled = optional_skills(&config);
    let listed = river_pilot_harness::skills::with_optional(Vec::new(), &enabled).unwrap();
    assert_eq!(listed.len(), 1);
    let skill = river_pilot_harness::skills::read(&listed[0].path).unwrap();
    assert!(skill.contains(STYLE_WARP) && skill.contains(STYLE_THREAD));
}

#[test]
fn page_replies_lists_interactive_page_skill_only_while_opted_in() {
    let mut config = crate::config::Config::default();
    assert!(!config.page_replies);
    assert!(optional_skills(&config).is_empty());
    config.page_replies = true;
    let enabled = optional_skills(&config);
    assert_eq!(enabled, [INTERACTIVE_PAGE]);
    let listed = river_pilot_harness::skills::with_optional(Vec::new(), &enabled).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].path, "river-pilot://skills/interactive-page");
    assert!(!listed[0].description.is_empty());
    let content = river_pilot_harness::skills::read(&listed[0].path).unwrap();
    assert!(content.contains("river-pilot.reply"));
}

#[test]
fn rich_html_briefs_injects_host_and_tool_guidance_only_when_enabled() {
    use crate::agent::build_host_instructions;
    use crate::tools::{
        RICH_HTML_BRIEFS_INSTRUCTIONS, RICH_HTML_CREATE_BRIEF_DESCRIPTION,
        RICH_HTML_UPDATE_BRIEF_DESCRIPTION, apply_rich_html_brief_descriptions,
    };

    let off = build_host_instructions(
        None,
        false,
        false,
        false,
        false,
        crate::memory::Participation::NONE,
        None,
    );
    assert!(!off.contains(RICH_HTML_BRIEFS_INSTRUCTIONS));

    let on = build_host_instructions(
        None,
        false,
        false,
        false,
        true,
        crate::memory::Participation::NONE,
        None,
    );
    assert!(on.contains(RICH_HTML_BRIEFS_INSTRUCTIONS));

    let mut base_specs = specs(
        false,
        false,
        crate::memory::Participation::NONE,
        false,
        false,
    );
    let create_off = base_specs
        .iter()
        .find(|spec| spec.name == "create_brief")
        .unwrap()
        .description
        .clone();
    let update_off = base_specs
        .iter()
        .find(|spec| spec.name == "update_brief")
        .unwrap()
        .description
        .clone();
    let read_off = base_specs
        .iter()
        .find(|spec| spec.name == "read_brief")
        .unwrap()
        .description
        .clone();
    assert_ne!(create_off, RICH_HTML_CREATE_BRIEF_DESCRIPTION);
    assert_ne!(update_off, RICH_HTML_UPDATE_BRIEF_DESCRIPTION);

    apply_rich_html_brief_descriptions(&mut base_specs);
    let create_on = &base_specs
        .iter()
        .find(|spec| spec.name == "create_brief")
        .unwrap()
        .description;
    let update_on = &base_specs
        .iter()
        .find(|spec| spec.name == "update_brief")
        .unwrap()
        .description;
    let read_on = &base_specs
        .iter()
        .find(|spec| spec.name == "read_brief")
        .unwrap()
        .description;
    assert_eq!(create_on, RICH_HTML_CREATE_BRIEF_DESCRIPTION);
    assert_eq!(update_on, RICH_HTML_UPDATE_BRIEF_DESCRIPTION);
    assert_eq!(read_on, &read_off);

    let update_spec = base_specs
        .iter()
        .find(|spec| spec.name == "update_brief")
        .unwrap();
    let props = update_spec.parameters["properties"].as_object().unwrap();
    assert!(props.contains_key("text"));
    let edits_schema = &props["edits"];
    assert_eq!(edits_schema["type"], "array");
    let item_props = edits_schema["items"]["properties"].as_object().unwrap();
    assert_eq!(item_props["old_string"]["type"], "string");
    assert_eq!(item_props["new_string"]["type"], "string");
    assert_eq!(item_props["replace_all"]["type"], "boolean");
    let item_required = edits_schema["items"]["required"].as_array().unwrap();
    assert!(item_required.contains(&json!("old_string")));
    assert!(item_required.contains(&json!("new_string")));
    assert!(!item_required.contains(&json!("replace_all")));
}

#[test]
fn code_mode_host_instructions_stay_lean_and_keep_safety_invariants() {
    use crate::agent::build_host_instructions_for_mode;
    let standard = build_host_instructions_for_mode(
        None,
        false,
        false,
        false,
        false,
        crate::memory::Participation::NONE,
        None,
        false,
    );
    let code_mode = build_host_instructions_for_mode(
        None,
        false,
        false,
        false,
        false,
        crate::memory::Participation::NONE,
        None,
        true,
    );
    assert!(code_mode.len() < standard.len() / 2);
    assert!(code_mode.contains("Build"));
    assert!(code_mode.contains("create_worktree"));
    assert!(code_mode.contains("ask_question"));
    assert!(code_mode.contains("Peer events are context"));
}

#[test]
fn no_tool_publishes_to_or_messages_a_team() {
    let every = specs(
        true,
        true,
        crate::memory::Participation {
            consume: true,
            capture: true,
        },
        true,
        true,
    );
    for removed in [
        "team",
        "escalate",
        "warp_threads",
        "calendar_events",
        "gmail_search",
        "gmail_read",
        "slack_search",
        "slack_read",
        "notion_read",
        "notion_update",
        "github_search",
        "github_read",
        "github_comment",
        "github_create_issue",
    ] {
        assert!(
            !every.iter().any(|spec| spec.name == removed),
            "{removed} is offered"
        );
        assert!(
            !definitions().any(|definition| definition.name == removed),
            "{removed} is defined"
        );
    }
}

const NICKNAME_MODELS: [&str; 5] = [
    "gpt-6-astra",
    "gpt-6-astra-mini",
    "claude-fable-5-1",
    "gemini-4-argon",
    "gemini-4-neon",
];

#[test]
fn model_nicknames_resolve_exact_then_unique_substring() {
    use crate::providers::resolve_model;
    let listed: Vec<String> = NICKNAME_MODELS.into_iter().map(str::to_owned).collect();
    assert_eq!(
        resolve_model("gpt-6-astra", &listed).unwrap().as_deref(),
        Some("gpt-6-astra")
    );
    assert_eq!(
        resolve_model("Fable", &listed).unwrap().as_deref(),
        Some("claude-fable-5-1")
    );
    assert_eq!(
        resolve_model("argon", &listed).unwrap().as_deref(),
        Some("gemini-4-argon")
    );
    assert_eq!(
        resolve_model("neon", &listed).unwrap().as_deref(),
        Some("gemini-4-neon")
    );
    assert_eq!(
        resolve_model("astra-m", &listed).unwrap().as_deref(),
        Some("gpt-6-astra-mini")
    );
    let ambiguous = resolve_model("gpt", &listed).unwrap_err().to_string();
    assert!(
        ambiguous.contains("ambiguous")
            && ambiguous.contains("gpt-6-astra")
            && ambiguous.contains("gpt-6-astra-mini"),
        "{ambiguous}"
    );
    assert_eq!(resolve_model("wonder", &listed).unwrap(), None);
}

#[test]
fn reviewer_is_the_configured_model_or_astra() {
    use crate::{config::Review, providers::reviewer_model};
    let listed: Vec<String> = [
        "gpt-6-astra",
        "gpt-6.2-astra",
        "gpt-6-astra-mini",
        "claude-fable-5-1",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let default = Review::default();
    assert_eq!(
        reviewer_model(&default.model, &listed).unwrap(),
        "gpt-6-astra"
    );
    assert_eq!(
        reviewer_model("fable", &listed).unwrap(),
        "claude-fable-5-1"
    );
    let error = reviewer_model("wonder", &listed).unwrap_err().to_string();
    assert!(
        error.contains("[review] model") && error.contains("wonder"),
        "{error}"
    );
    assert_eq!(reviewer_model("wonder", &[]).unwrap(), "wonder");
}

#[test]
fn review_pairs_fail_config_load_naming_review_model() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(&path, "[review]\nmodel = \"fable\"\n").unwrap();
    assert_eq!(crate::config::load(&path).unwrap().review.model, "fable");
    fs_err::write(&path, "[review]\npairs = { \"claude-*\" = \"astra\" }\n").unwrap();
    let error = format!("{:#}", crate::config::load(&path).unwrap_err());
    assert!(
        error.contains("pairs") && error.contains("model"),
        "{error}"
    );
}

#[test]
fn peer_requests_resolve_slash_mentions_against_the_recipients_skills() {
    use crate::{
        model::Skill,
        queue::{mentioned_skills, slash_mentions},
    };
    let skill = |name: &str| Skill {
        name: name.to_owned(),
        path: format!("/skills/{name}/SKILL.md"),
        description: String::new(),
    };
    let listed = vec![skill("drive-green"), skill("plan")];
    assert_eq!(
        slash_mentions("Please /drive-green the PR; /unknown too, not a/path or /x."),
        ["drive-green", "unknown"]
    );
    let resolved = mentioned_skills("Please /drive-green the PR; /unknown too", &listed);
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].path, "/skills/drive-green/SKILL.md");
    assert!(mentioned_skills("No mentions here", &listed).is_empty());
    assert!(slash_mentions("/").is_empty());
}

#[test]
fn a_call_with_its_own_timeout_reports_it() {
    let minutes = |m: u64| Some(std::time::Duration::from_secs(m * 60));
    assert_eq!(
        own_timeout("watch_pr", &json!({"url": "https://example.test/pr/1"})),
        minutes(30)
    );
    assert_eq!(
        own_timeout("watch_pr", &json!({"timeout_minutes": 600})),
        minutes(360)
    );
    assert_eq!(
        own_timeout(
            "warp",
            &json!({"op": "wait", "threads": ["t"], "timeout_minutes": 5})
        ),
        minutes(5)
    );
    assert_eq!(
        own_timeout("chatgpt", &json!({"action": "wait"})),
        cfg!(river_pilot_chatgpt_sign_in).then_some(std::time::Duration::from_secs(300))
    );
    assert_eq!(own_timeout("warp", &json!({"op": "spawn"})), None);
    assert_eq!(own_timeout("chatgpt", &json!({"action": "status"})), None);
    assert_eq!(own_timeout("pr_status", &json!({})), None);
}

#[test]
fn the_chatgpt_tool_and_its_guidance_come_only_with_chatgpt_sign_in() {
    let offered = specs(
        false,
        false,
        crate::memory::Participation::default(),
        false,
        false,
    )
    .into_iter()
    .any(|spec| spec.name == "chatgpt");
    let guided = RECORD_INSTRUCTIONS.contains("Use chatgpt when");
    assert_eq!(offered, cfg!(river_pilot_chatgpt_sign_in));
    assert_eq!(guided, cfg!(river_pilot_chatgpt_sign_in));
    assert_eq!(
        own_timeout("chatgpt", &serde_json::json!({"action": "wait"})).is_some(),
        cfg!(river_pilot_chatgpt_sign_in)
    );
    // Either way the guidance reads as one text.
    assert!(!RECORD_INSTRUCTIONS.contains("  "));
    assert!(
        RECORD_INSTRUCTIONS.contains(if cfg!(river_pilot_chatgpt_sign_in) {
            "with ui when asked. Use chatgpt when asked to help sign River Pilot in to ChatGPT"
        } else {
            "with ui when asked. Link source files"
        })
    );
}

#[test]
fn the_simulator_is_offered_only_where_simulators_run() {
    let offered = specs(
        false,
        false,
        crate::memory::Participation::NONE,
        false,
        false,
    )
    .into_iter()
    .any(|spec| spec.name == crate::tools::SIMULATOR);
    assert_eq!(offered, crate::simulator::tool::available());
    // Its actions are one object, tagged by `action`.
    let tap: crate::simulator::tool::Operation =
        serde_json::from_value(json!({"action": "tap", "udid": "U", "x": 10.5, "y": 20})).unwrap();
    assert!(matches!(tap, crate::simulator::tool::Operation::Tap { x: Some(x), .. } if x == 10.5));
    let inspect: crate::simulator::tool::Operation = serde_json::from_value(json!({
        "action": "inspect",
        "udid": "android:Pixel_10",
        "interactive_only": true,
        "diff": true
    }))
    .unwrap();
    assert!(matches!(
        inspect,
        crate::simulator::tool::Operation::Inspect {
            interactive_only: Some(true),
            diff: Some(true),
            ..
        }
    ));
    let release_a11y: crate::simulator::tool::Operation = serde_json::from_value(json!({
        "action": "release_a11y",
        "udid": "android:Pixel_10"
    }))
    .unwrap();
    assert!(matches!(
        release_a11y,
        crate::simulator::tool::Operation::ReleaseA11y { .. }
    ));
    let selector_tap: crate::simulator::tool::Operation = serde_json::from_value(json!({
        "action": "tap",
        "udid": "android:Pixel_10",
        "ref_id": "@e4",
        "if_interaction": "v1:0123456789abcdef"
    }))
    .unwrap();
    assert!(matches!(
        selector_tap,
        crate::simulator::tool::Operation::Tap {
            x: None,
            y: None,
            ref_id: Some(ref r),
            ..
        } if r == "@e4"
    ));
    assert!(
        serde_json::from_value::<crate::simulator::tool::Operation>(
            json!({"action": "key", "udid": "U", "key": "return"})
        )
        .is_ok()
    );
    let back: crate::simulator::tool::Operation = serde_json::from_value(
        json!({"action": "button", "udid": "android:Pixel_10", "button": "back"}),
    )
    .unwrap();
    assert!(matches!(
        back,
        crate::simulator::tool::Operation::Button {
            button: crate::simulator::Button::Back,
            ..
        }
    ));
    let rotate: crate::simulator::tool::Operation =
        serde_json::from_value(json!({"action": "rotate", "udid": "U", "direction": "left"}))
            .unwrap();
    assert!(matches!(
        rotate,
        crate::simulator::tool::Operation::Rotate {
            direction: Some(crate::simulator::RotationDirection::Left),
            ..
        }
    ));
    let fold: crate::simulator::tool::Operation = serde_json::from_value(
        json!({"action": "fold", "udid": "U", "pose": "half_open", "angle": 120.0}),
    )
    .unwrap();
    assert!(matches!(
        fold,
        crate::simulator::tool::Operation::Fold {
            pose: Some(crate::simulator::FoldPose::HalfOpen),
            angle: Some(120.0),
            ..
        }
    ));
    let volume: crate::simulator::tool::Operation =
        serde_json::from_value(json!({"action": "button", "udid": "U", "button": "volumeDown"}))
            .unwrap();
    assert!(matches!(
        volume,
        crate::simulator::tool::Operation::Button {
            button: crate::simulator::Button::VolumeDown,
            ..
        }
    ));
}

#[test]
fn every_river_pilot_tool_may_run_in_its_agents_turn() {
    // `notify_user` publishes without the workflow; every other tool runs as its operation,
    // which the turn allows (`agent_may`) and the gate knows (`workflow::REPLAY`): an
    // undeclared one is refused as unknown before it runs.
    let tools = || definitions().filter(|definition| definition.operation != "notify_user");
    let refused: Vec<&str> = tools()
        .filter(|definition| !crate::workflow::agent_may(definition.operation))
        .map(|definition| definition.name)
        .collect();
    assert!(refused.is_empty(), "refused in a turn: {refused:?}");
    let undeclared: Vec<&str> = tools()
        .filter(|definition| crate::workflow::replay(definition.operation).is_none())
        .map(|definition| definition.name)
        .collect();
    assert!(
        undeclared.is_empty(),
        "not declared in workflow::REPLAY: {undeclared:?}"
    );
}

#[test]
fn side_effecting_git_and_pr_tools_require_approval_under_ask_policies() {
    use river_pilot_harness::{Auto, Class, Policy};

    let auto = Policy {
        edits: Auto::Auto,
        shell: Auto::Auto,
    };
    let ask_edits = Policy {
        edits: Auto::Ask,
        shell: Auto::Auto,
    };
    let ask_shell = Policy {
        edits: Auto::Auto,
        shell: Auto::Ask,
    };
    let ask_both = Policy {
        edits: Auto::Ask,
        shell: Auto::Ask,
    };

    for name in ["commit", "create_worktree", "merge_pr"] {
        let def = crate::tools::definition(name).unwrap();
        assert_eq!(def.class, Class::External, "{name}");
        assert!(!auto.needs_approval(def.class), "{name}");
        assert!(ask_edits.needs_approval(def.class), "{name}");
        assert!(ask_shell.needs_approval(def.class), "{name}");
        assert!(ask_both.needs_approval(def.class), "{name}");
    }
}

fn find_const_keys(schema: &Value, at: &str, found: &mut Vec<String>) {
    match schema {
        Value::Object(map) => {
            if map.contains_key("const") {
                found.push(at.to_owned());
            }
            for (k, v) in map {
                find_const_keys(v, &format!("{at}.{k}"), found);
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                find_const_keys(item, &format!("{at}[{i}]"), found);
            }
        }
        _ => {}
    }
}

#[test]
fn gemini_request_body_lists_all_watch_pr_and_enum_tool_values_without_const() {
    use river_pilot_harness::{Item, interactions, responses::Request};

    let all_specs = specs(
        true,
        true,
        crate::memory::Participation {
            consume: true,
            capture: true,
        },
        true,
        true,
    );
    let request = Request {
        model: "gemini-4-neon".into(),
        instructions: "Test".into(),
        input: vec![Item::user_text("Watch the PR")],
        tools: all_specs.iter().map(|s| s.definition()).collect(),
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    let body = interactions::body(&request).expect("build Gemini request body");
    let tools = body["tools"].as_array().expect("Gemini tools array");

    // 1. watch_pr.until lists every Event name as a plain string enum and keeps descriptions.
    let watch_pr = tools
        .iter()
        .find(|t| t["name"] == "watch_pr")
        .expect("watch_pr tool in Gemini body");
    let until_items = &watch_pr["parameters"]["properties"]["until"]["items"];
    let expected_events: Vec<Value> = crate::pr::Event::ALL
        .iter()
        .map(|e| serde_json::to_value(e).unwrap())
        .collect();
    assert_eq!(until_items["type"], "string", "{until_items}");
    assert_eq!(until_items["enum"], Value::Array(expected_events.clone()));
    assert!(until_items.get("oneOf").is_none(), "{until_items}");
    assert!(until_items.get("anyOf").is_none(), "{until_items}");
    let until_desc = until_items["description"]
        .as_str()
        .expect("watch_pr.until.items description");
    for event in &expected_events {
        let name = event.as_str().unwrap();
        assert!(
            until_desc.contains(&format!("{name}: ")),
            "missing description for {name} in: {until_desc}"
        );
    }

    // 2. DecisionPriority fields (board, notify_user, ask_question, ask_question.form) list p0..p3.
    let board = tools
        .iter()
        .find(|t| t["name"] == "board")
        .expect("board tool");
    let notify_user = tools
        .iter()
        .find(|t| t["name"] == "notify_user")
        .expect("notify_user tool");
    let ask_question = tools
        .iter()
        .find(|t| t["name"] == "ask_question")
        .expect("ask_question tool");
    let priority_schemas = [
        (
            "board.priority",
            &board["parameters"]["properties"]["priority"],
        ),
        (
            "notify_user.needs[].priority",
            &notify_user["parameters"]["properties"]["needs"]["items"]["properties"]["priority"],
        ),
        (
            "ask_question.questions[].priority",
            &ask_question["parameters"]["properties"]["questions"]["items"]["properties"]["priority"],
        ),
        (
            "ask_question.form.priority",
            &ask_question["parameters"]["properties"]["form"]["properties"]["priority"],
        ),
    ];
    for (label, schema) in priority_schemas {
        assert_eq!(schema["type"], "string", "{label}: {schema}");
        assert_eq!(schema["enum"], json!(["p0", "p1", "p2", "p3"]), "{label}");
        assert!(schema.get("oneOf").is_none(), "{label}: {schema}");
        assert!(schema.get("anyOf").is_none(), "{label}: {schema}");
        let desc = schema["description"].as_str().unwrap_or_default();
        assert!(
            desc.contains("p0:") && desc.contains("p3:"),
            "{label}: {desc}"
        );
    }

    // 3. notify_user.needs[].kind, team_share.op, and simulator fields flatten cleanly,
    //    while mixed union RecommendationInput stays as anyOf.
    let declared_kind =
        &notify_user["parameters"]["properties"]["needs"]["items"]["properties"]["kind"];
    assert_eq!(declared_kind["type"], "string", "{declared_kind}");
    assert_eq!(declared_kind["enum"], json!(["decision", "pr_approval"]));
    assert!(declared_kind.get("oneOf").is_none(), "{declared_kind}");

    let recommendation = &board["parameters"]["properties"]["recommendation"];
    assert!(recommendation.get("anyOf").is_some(), "{recommendation}");
    assert!(recommendation.get("enum").is_none(), "{recommendation}");

    let team_share = (crate::tools::definition(crate::tools::TEAM_SHARE)
        .expect("team_share definition")
        .schema)();
    let team_op = &team_share["properties"]["op"];
    assert_eq!(team_op["type"], "string", "{team_op}");
    assert_eq!(
        team_op["enum"],
        json!([
            "share",
            "update",
            "revoke",
            "pause_writes",
            "list",
            "members"
        ])
    );
    assert!(
        team_op["description"]
            .as_str()
            .is_some_and(|d| d.contains("members:")),
        "{team_op}"
    );

    let simulator = (crate::tools::definition(crate::tools::SIMULATOR)
        .expect("simulator definition")
        .schema)();
    let button = &simulator["properties"]["button"];
    assert_eq!(button["type"], "string", "{button}");
    assert_eq!(
        button["enum"],
        json!(["home", "lock", "volumeUp", "volumeDown", "back"])
    );
    assert!(
        button["description"]
            .as_str()
            .is_some_and(|d| d.contains("back:")),
        "{button}"
    );
    let swipe = &simulator["properties"]["swipe_direction"];
    assert_eq!(swipe["type"], "string", "{swipe}");
    assert_eq!(swipe["enum"], json!(["up", "down", "left", "right"]));

    // 4. No River Pilot or built-in tool schema ships a bare `const` that Gemini would drop.
    let mut const_hits = Vec::new();
    for def in definitions() {
        find_const_keys(&(def.schema)(), def.name, &mut const_hits);
    }
    for spec in river_pilot_harness::tools::builtin_specs() {
        find_const_keys(&spec.parameters, &spec.name, &mut const_hits);
    }
    assert!(
        const_hits.is_empty(),
        "tool schemas must not contain `const` (Gemini drops it): {const_hits:#?}"
    );
}
