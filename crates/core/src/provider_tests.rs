use super::*;

/// The build script's settings, compiled here so their checks (the
/// sign-in gate's here, the telemetry endpoint's in
/// `telemetry_export_tests`) can be tested.
#[path = "../build_settings.rs"]
#[expect(
    dead_code,
    reason = "only the checks are tested; the build script runs the rest"
)]
pub(crate) mod build_settings;

#[test]
fn every_preset_parses_and_names_valid_providers() {
    let presets = presets();
    assert_eq!(presets.len(), FILES.len());
    let mut ids = std::collections::BTreeSet::new();
    for preset in presets {
        assert!(ids.insert(preset.id.as_str()), "{} twice", preset.id);
        assert!(!preset.name.is_empty() && !preset.description.is_empty());
        for provider in &preset.providers {
            assert_eq!(provider.preset, preset.id);
            provider.validate().unwrap();
            match preset.connect {
                Connect::Key => assert!(
                    matches!(provider.credential, Credential::Env(_)),
                    "{}: a key preset reads its key from the environment by default",
                    preset.id
                ),
                Connect::SignIn => assert_eq!(provider.account(), Some(preset.sign_in.as_str())),
                Connect::Local | Connect::Custom => {
                    assert_eq!(provider.credential, Credential::None)
                }
            }
        }
    }
    for wanted in ["openai", "anthropic", "google", "openrouter", "custom"] {
        assert!(preset(wanted).is_some(), "{wanted}");
    }
    assert_eq!(preset("custom").unwrap().connect, Connect::Custom);
    assert_eq!(preset("custom").unwrap().providers[0].api, Api::Chat);
}

#[test]
fn hosted_signin_preset_parses_with_offer_and_oauth() {
    let hosted_files: Vec<&str> = FILES
        .iter()
        .copied()
        .filter_map(|(file, raw)| {
            parse(file, raw)
                .ok()
                .filter(|p| p.first_run && p.connect == Connect::SignIn)
                .map(|_| file)
        })
        .collect();
    assert_eq!(
        hosted_files.len(),
        1,
        "expected exactly one first-run hosted sign-in preset"
    );
    let file = hosted_files[0];
    let hosted = preset(file).expect("hosted sign-in preset parses");
    assert_eq!(hosted.connect, Connect::SignIn);
    assert_eq!(hosted.sign_in, file);
    assert!(hosted.offer.is_some());
    assert!(hosted.oauth.is_some());
}

/// What a preset says of itself stands beside its offer, whose models its
/// service changes after a build ships: it names none of them, and a preset
/// with multi-vendor live promotions does not limit its fallback copy to open
/// source models.
#[test]
fn a_description_names_no_model_its_offer_may_drop() {
    let mut offers = 0;
    for preset in presets() {
        let Some(offer) = &preset.offer else {
            continue;
        };
        offers += 1;
        let off_title = offer
            .off
            .as_ref()
            .map(|off| off.title.as_str())
            .unwrap_or("");
        for copy in [
            &preset.description,
            &offer.serves,
            &offer.tagline,
            off_title,
        ] {
            for model in &offer.model_names {
                assert!(
                    !copy.contains(&model.name),
                    "{}: {copy:?} names {}, which may leave the offer",
                    preset.id,
                    model.name
                );
            }
            if !offer.live.is_empty() {
                let lower = copy.to_ascii_lowercase();
                assert!(
                    !lower.contains("open source") && !lower.contains("open models"),
                    "{}: {copy:?} narrows a multi-vendor offer to open-source models",
                    preset.id,
                );
            }
        }
    }
    assert!(offers > 0, "no preset has an offer");
}

/// A promotion an offer's service may switch on is one the preset can show
/// whole: a name and a card for each of its models, each card under a brand
/// with a mark.
#[test]
fn a_live_promotion_has_a_name_and_a_branded_card_for_each_model() {
    let mut promotions = 0;
    for (file, raw) in FILES.iter().copied() {
        let preset = parse(file, raw).unwrap();
        let Some(offer) = &preset.offer else {
            continue;
        };
        if !offer.live.is_empty() {
            let answer = presets_answer(std::slice::from_ref(&preset), |_| false).unwrap();
            let wire = &answer[0]["offer"];
            // A pre-promotion window only reads cards, even when every model is offered.
            assert!(
                wire["cards"]
                    .as_array()
                    .is_none_or(|cards| cards.len() <= 2)
            );
            assert_eq!(
                wire["liveCards"],
                serde_json::to_value(&offer.live_cards).unwrap()
            );
        }
        for live in &offer.live {
            promotions += 1;
            assert!(!live.models.is_empty(), "{file}: a promotion names models");
            for model in &live.models {
                assert!(
                    offer.model_names.iter().any(|name| &name.id == model),
                    "{file}: no name for {model}"
                );
                let card = offer
                    .live_cards
                    .iter()
                    .find(|card| card.model.as_ref() == Some(model))
                    .unwrap_or_else(|| panic!("{file}: no card for {model}"));
                assert!(
                    card.brand.is_some() && card.icon.is_some(),
                    "{file}: {model}"
                );
            }
        }
    }
    assert!(promotions > 0, "no preset has a live promotion to check");
}

/// An offer card's brand and mark come together, and the mark is held to
/// the same grid as a preset's icon.
#[test]
fn an_offer_card_is_refused_with_half_a_brand_or_a_mark_off_the_grid() {
    let (file, raw) = FILES
        .iter()
        .copied()
        .find(|(file, raw)| parse(file, raw).is_ok_and(|preset| preset.offer.is_some()))
        .expect("a preset with an offer");
    let with = |card: &str| format!("{raw}\n[[offer.cards]]\nheadline = [\"Free\"]\n{card}\n");
    assert!(parse(file, &with("brand = \"Lab\"\nicon = \"M2 2h20v20H2Z\"")).is_ok());
    let error = |card: &str| parse(file, &with(card)).expect_err(card).to_string();
    assert!(error("brand = \"Lab\"").contains("together"));
    assert!(error("icon = \"M2 2h20v20H2Z\"").contains("together"));
    assert!(error("brand = \"Lab\"\nicon = \"M2 2h40\"").contains("icon"));
}

/// A preset can be offered as an experiment: clients get `experimental`,
/// which Settings and `sign-in` show, only from a preset that says so.
#[test]
fn a_preset_says_it_is_experimental_only_when_it_is() {
    let text = |experimental: &str| {
        format!(
            "id = \"lab\"\nname = \"Lab\"\ndescription = \"A lab's models.\"\nconnect = \"key\"\n{experimental}\nnotice = \"Billed per token from your lab credit.\"\n\n[[providers]]\nid = \"lab\"\napi = \"chat\"\nbaseUrl = \"https://api.lab.example/v1\"\ncredential = \"env:LAB_API_KEY\"\n"
        )
    };
    let lab = parse("lab", &text("experimental = true")).unwrap();
    assert!(lab.experimental);
    let sent = serde_json::to_value(&lab).unwrap();
    assert_eq!(sent["experimental"], true);
    assert_eq!(sent["notice"], "Billed per token from your lab credit.");

    let regular = parse("lab", &text("")).unwrap();
    assert!(!regular.experimental);
    assert!(
        serde_json::to_value(&regular)
            .unwrap()
            .get("experimental")
            .is_none()
    );
}

/// A key preset `id`, whose keys start as `prefixes`, a TOML array, says.
fn keyed(id: &str, prefixes: &str) -> String {
    format!(
        "id = \"{id}\"\nname = \"Lab\"\ndescription = \"A lab's models.\"\nconnect = \"key\"\nkeyPrefixes = {prefixes}\n\n[[providers]]\nid = \"{id}\"\napi = \"chat\"\nbaseUrl = \"https://api.lab.example/v1\"\ncredential = \"env:LAB_API_KEY\"\n"
    )
}

/// A key preset says how its vendor's keys start: clients get `keyPrefixes`,
/// as the file writes it, only from a preset that names some.
#[test]
fn a_key_preset_says_how_its_keys_start() {
    let lab = parse("lab", &keyed("lab", r#"["lab-", "lab_live_"]"#)).unwrap();
    assert_eq!(lab.key_prefixes, ["lab-", "lab_live_"]);
    let sent = serde_json::to_value(&lab).unwrap();
    assert_eq!(
        sent["keyPrefixes"],
        serde_json::json!(["lab-", "lab_live_"])
    );
    assert_eq!(serde_json::from_value::<Preset>(sent).unwrap(), lab);

    let unmarked = parse("lab", &keyed("lab", "[]")).unwrap();
    assert!(unmarked.key_prefixes.is_empty());
    let sent = serde_json::to_value(&unmarked).unwrap();
    assert!(sent.get("keyPrefixes").is_none(), "{sent}");
}

#[test]
fn key_prefixes_are_refused_where_they_could_name_no_key() {
    let refused = |text: &str| {
        let error = parse("lab", text).expect_err(text).to_string();
        assert!(
            error.starts_with("presets/lab.toml: ") && error.contains("keyPrefixes"),
            "{error}"
        );
        error
    };
    // Only a key preset has keys to tell by how they start.
    let key = keyed("lab", r#"["lab-"]"#);
    for connect in [
        "connect = \"local\"",
        "connect = \"custom\"",
        "connect = \"sign-in\"\nsignIn = \"chatgpt\"",
    ] {
        let error = refused(&key.replace("connect = \"key\"", connect));
        assert!(error.contains("only a key preset"), "{connect}: {error}");
    }
    // Too short to tell one vendor's keys from another's, or not what a key
    // is made of. A TOML basic string writes a tab as `\t`.
    for prefixes in [
        r#"[""]"#,
        r#"["sk"]"#,
        r#"["lab-", "l-"]"#,
        r#"["lab key-"]"#,
        r#"["lab-\t"]"#,
        r#"[" lab-"]"#,
        r#"["läb-"]"#,
    ] {
        let error = refused(&keyed("lab", prefixes));
        assert!(error.contains("at least 3 ASCII characters"), "{error}");
    }
    // Three characters are enough.
    parse("lab", &keyed("lab", r#"["lb_"]"#)).unwrap();
}

/// The presets whose keys `key` starts as, by id.
fn named_by<'a>(presets: &'a [Preset], key: &str) -> Vec<&'a str> {
    let names = |preset: &&Preset| {
        let mut prefixes = preset.key_prefixes.iter();
        prefixes.any(|prefix| key.starts_with(prefix.as_str()))
    };
    let named = presets.iter().filter(names);
    named.map(|preset| preset.id.as_str()).collect()
}

/// A key names at most one preset, so merging refuses two presets one of
/// whose prefixes starts the other's, whichever file comes first.
#[test]
fn merged_presets_share_no_start_of_a_key() {
    let merged = |lab: &str, den: &str| {
        let (lab, den) = (keyed("lab", lab), keyed("den", den));
        parse_and_merge_presets(&[("lab", lab.as_str())], &[("den", den.as_str())])
    };
    let apart = merged(r#"["lab-", "lab_live_"]"#, r#"["den-"]"#).unwrap();
    assert_eq!(named_by(&apart, "lab_live_0123"), ["lab"]);
    assert_eq!(named_by(&apart, "den-0123"), ["den"]);
    assert!(named_by(&apart, "elsewhere-0123").is_empty());
    for (lab, den) in [
        (r#"["lab-"]"#, r#"["lab-"]"#),
        (r#"["lab-"]"#, r#"["lab-den-"]"#),
        (r#"["lab-den-"]"#, r#"["lab-"]"#),
        (r#"["lab_", "lab-den-"]"#, r#"["den-", "lab-"]"#),
    ] {
        let error = merged(lab, den).expect_err(den).to_string();
        assert!(
            error.starts_with("presets/") && error.contains("keyPrefixes"),
            "{error}"
        );
        assert!(
            error.contains("presets/lab.toml") && error.contains("presets/den.toml"),
            "it names both files: {error}"
        );
    }
    // One preset may say the same start twice over: its keys still name it
    // alone.
    let nested = keyed("lab", r#"["lab-", "lab-live-"]"#);
    let nested = [("lab", nested.as_str())];
    let alone = parse_and_merge_presets(&nested, &[]).unwrap();
    assert_eq!(named_by(&alone, "lab-live-0123"), ["lab"]);
    // An extension's preset takes the base one's place, so the two are not
    // held against each other.
    let replaced = parse_and_merge_presets(&nested, &nested).unwrap();
    assert_eq!(named_by(&replaced, "lab-0123"), ["lab"]);
}

/// The presets River Pilot ships tell a key's vendor by how it starts: no
/// prefix of one starts another's, and those whose keys all start `sk-` are
/// told apart, while a key that says no more than `sk-` names none.
#[test]
fn a_shipped_key_names_at_most_one_preset() {
    let presets = presets();
    let prefixes: Vec<(&str, &str)> = presets
        .iter()
        .flat_map(|preset| {
            let prefixes = preset.key_prefixes.iter();
            prefixes.map(move |prefix| (preset.id.as_str(), prefix.as_str()))
        })
        .collect();
    for (id, prefix) in &prefixes {
        assert_eq!(preset(id).unwrap().connect, Connect::Key, "{id}");
        for (other, longer) in &prefixes {
            assert!(
                id == other || !longer.starts_with(prefix),
                "{id}'s {prefix:?} starts {other}'s {longer:?}"
            );
        }
        // A key made of the prefix and more names its preset alone.
        assert_eq!(named_by(presets, &format!("{prefix}0123456789")), [*id]);
    }
    assert_eq!(named_by(presets, "sk-ant-api03-0123"), ["anthropic"]);
    assert_eq!(named_by(presets, "sk-or-v1-0123"), ["openrouter"]);
    assert_eq!(named_by(presets, "sk-proj-0123"), ["openai"]);
    assert_eq!(named_by(presets, "sk-svcacct-0123"), ["openai"]);
    assert!(named_by(presets, "sk-0123456789abcdef").is_empty());
}

/// The ids of the presets `answer`, `provider_presets`' answer, says have
/// their key in the environment.
fn in_environment(answer: &serde_json::Value) -> Vec<&str> {
    let entries = answer.as_array().unwrap().iter();
    let set = entries.filter(|entry| entry.get("keyInEnvironment").is_some());
    set.map(|entry| {
        assert_eq!(entry["keyInEnvironment"], true, "{entry}");
        entry["id"].as_str().unwrap()
    })
    .collect()
}

/// `provider_presets` says which key presets' keys the environment sets, and
/// no more: a preset whose variable is not set, or that takes no key, is
/// answered as it is written.
#[test]
fn the_presets_answer_says_which_keys_the_environment_sets() {
    let answer = |env: &[&str]| presets_answer(presets(), |name| env.contains(&name)).unwrap();
    let written = serde_json::to_value(presets()).unwrap();
    assert_eq!(answer(&[]), written);
    assert!(in_environment(&answer(&[])).is_empty());

    assert_eq!(in_environment(&answer(&["OPENAI_API_KEY"])), ["openai"]);
    assert_eq!(
        in_environment(&answer(&["GEMINI_API_KEY", "ANTHROPIC_API_KEY"])),
        ["anthropic", "google"]
    );
    // A variable no preset reads sets up none.
    assert!(in_environment(&answer(&["PATH"])).is_empty());

    // Whatever the environment sets, only a key preset has a key there, and
    // nothing else about any preset changes.
    let mut every = presets_answer(presets(), |_| true).unwrap();
    let key_presets: Vec<&str> = presets()
        .iter()
        .filter(|preset| preset.connect == Connect::Key)
        .map(|preset| preset.id.as_str())
        .collect();
    assert_eq!(in_environment(&every), key_presets);
    for entry in every.as_array_mut().unwrap() {
        entry.as_object_mut().unwrap().remove("keyInEnvironment");
    }
    assert_eq!(every, written);
}

/// The variable asked about is the one the preset's first provider reads its
/// key from, and a key preset whose provider reads none has no key there.
#[test]
fn a_presets_key_variable_is_its_first_providers() {
    let lab = parse("lab", &keyed("lab", "[]")).unwrap();
    assert_eq!(lab.key_variable(), Some("LAB_API_KEY"));
    assert_eq!(
        preset("openai").unwrap().key_variable(),
        Some("OPENAI_API_KEY")
    );
    assert_eq!(preset("custom").unwrap().key_variable(), None);
    for preset in presets() {
        assert_eq!(
            preset.key_variable().is_some(),
            preset.connect == Connect::Key,
            "{}",
            preset.id
        );
    }

    let asked = std::cell::RefCell::new(Vec::new());
    let env = |name: &str| {
        asked.borrow_mut().push(name.to_owned());
        true
    };
    let answer = presets_answer(std::slice::from_ref(&lab), env).unwrap();
    assert_eq!(in_environment(&answer), ["lab"]);
    assert_eq!(*asked.borrow(), ["LAB_API_KEY"]);

    // A key the file gives another way is not one the environment sets.
    let mut given = lab.clone();
    given.providers[0].credential = Credential::None;
    assert_eq!(given.key_variable(), None);
    let answer = presets_answer(&[given], |_| true).unwrap();
    assert!(in_environment(&answer).is_empty());

    // Nor is a variable that only a preset taking no key names.
    let mut local = lab;
    local.connect = Connect::Local;
    let answer = presets_answer(&[local], |_| true).unwrap();
    assert!(in_environment(&answer).is_empty());
}

/// Whether any text in `value`, a field's name or what it holds, has `held`
/// in it.
fn carries(value: &serde_json::Value, held: &str) -> bool {
    match value {
        serde_json::Value::String(text) => text.contains(held),
        serde_json::Value::Array(items) => items.iter().any(|item| carries(item, held)),
        serde_json::Value::Object(fields) => fields
            .iter()
            .any(|(name, field)| name.contains(held) || carries(field, held)),
        _ => false,
    }
}

/// The answer says only that a key is set: asked with the process's own
/// environment (`env_set`) about a variable that is set there, it carries
/// none of what the variable holds.
#[test]
fn the_presets_answer_never_carries_a_variables_value() {
    // `PATH` is set in any test process, and long enough to be found.
    let held = std::env::var("PATH").unwrap();
    assert!(held.len() >= 4, "{held:?}");
    let text = keyed("lab", r#"["lab-"]"#).replace("env:LAB_API_KEY", "env:PATH");
    let lab = parse("lab", &text).unwrap();
    let answer = presets_answer(std::slice::from_ref(&lab), env_set).unwrap();
    assert_eq!(in_environment(&answer), ["lab"]);
    assert!(!carries(&answer, &held), "{answer}");
    // It names the variable, as the preset's file does, and no more.
    assert_eq!(answer[0]["providers"][0]["credential"], "env:PATH");
    assert!(carries(&answer, "env:PATH"));

    let absent = text.replace(
        "env:PATH",
        "env:RIVER_PILOT_TEST_VARIABLE_THAT_IS_NEVER_SET",
    );
    let lab = parse("lab", &absent).unwrap();
    let answer = presets_answer(&[lab], env_set).unwrap();
    assert!(in_environment(&answer).is_empty());
}

fn ids(providers: &[Provider]) -> Vec<&str> {
    providers
        .iter()
        .map(|provider| provider.id.as_str())
        .collect()
}

/// Whether `provider` is set up where the environment sets `env` and the
/// accounts `signed_in` are signed in.
fn set_up_with<'a>(
    env: &'a [&'a str],
    signed_in: &'a [&'a str],
) -> impl Fn(&Provider) -> bool + 'a {
    move |provider| {
        set_up(
            provider,
            |name| env.contains(&name),
            |account| signed_in.contains(&account),
        )
    }
}

/// ChatGPT's id where the build has its preset.
fn chatgpt() -> Option<&'static str> {
    preset("chatgpt").map(|_| "chatgpt")
}

#[test]
fn river_pilot_starts_with_the_default_presets_in_order() {
    let every = defaults_where(|_| true);
    let expected: Vec<&str> = chatgpt()
        .into_iter()
        .chain(["openrouter", "openai", "anthropic", "google"])
        .collect();
    assert_eq!(ids(&every), expected);
    validate(&every).unwrap();
    assert_eq!(
        defaults(),
        defaults_where(|provider| set_up(provider, env_set, |_| false))
    );
}

#[test]
fn river_pilot_starts_only_with_the_default_providers_that_are_set_up() {
    let started = |env: &[&str], signed_in: &[&str]| {
        defaults_where(set_up_with(env, signed_in))
            .into_iter()
            .map(|provider| provider.id)
            .collect::<Vec<_>>()
    };
    // A fresh install with no key in its environment starts with none:
    // nothing that still needs a key or a sign-in.
    assert!(started(&[], &[]).is_empty());
    assert_eq!(started(&["OPENAI_API_KEY"], &[]), ["openai"]);
    assert_eq!(started(&["OPENROUTER_API_KEY"], &[]), ["openrouter"]);
    assert_eq!(
        started(&["GEMINI_API_KEY", "ANTHROPIC_API_KEY"], &[]),
        ["anthropic", "google"]
    );
    // ChatGPT only once its account is signed in, in its place in the order,
    // where the build has it.
    assert_eq!(
        started(&["OPENAI_API_KEY"], &["chatgpt"]),
        chatgpt().into_iter().chain(["openai"]).collect::<Vec<_>>()
    );
    // Another account's sign-in sets up nothing here.
    assert!(started(&[], &["claude"]).is_empty());
    // An empty variable is no key.
    let openai = &preset("openai").unwrap().providers[0];
    assert!(!set_up(openai, |_| false, |_| true));
    assert!(set_up(openai, |name| name == "OPENAI_API_KEY", |_| false));
    for credential in [
        Credential::None,
        Credential::Token("k".into()),
        Credential::File("/k".into()),
    ] {
        let given = Provider {
            credential,
            ..openai.clone()
        };
        assert!(set_up(&given, |_| false, |_| false));
    }
}

#[test]
fn env_set_needs_a_value() {
    // The test process's own environment: PATH is set, an empty or absent
    // variable is not.
    assert!(env_set("PATH"));
    assert!(!env_set("RIVER_PILOT_TEST_VARIABLE_THAT_IS_NEVER_SET"));
}

fn copy(id: &str) -> Provider {
    preset(id).unwrap().providers[0].clone()
}

/// A preset's `nativePdfProviders` reaches only the providers it names, while
/// they point at the preset's own server, and never their saved config.
#[test]
fn native_pdf_reaches_only_named_preset_providers_and_never_saved_config() {
    for id in ["anthropic", "openai", "google"] {
        let provider = copy(id);
        assert!(provider.dialect_for("m", None).native_pdf, "{id}");
        let saved = toml::to_string(&provider).unwrap();
        assert!(!saved.to_ascii_lowercase().contains("pdf"), "{id}: {saved}");
        let loaded: Provider = toml::from_str(&saved).unwrap();
        assert!(loaded.dialect_for("m", None).native_pdf, "{id}");
        let mut moved = provider.clone();
        moved.base_url = "https://example.com/v1".into();
        assert!(!moved.dialect_for("m", None).native_pdf, "{id}");
        let mut renamed = provider;
        renamed.id = format!("{id}-copy");
        assert!(!renamed.dialect_for("m", None).native_pdf, "{id}");
    }
    for preset in presets() {
        for provider in &preset.providers {
            assert_eq!(
                provider.dialect_for("m", None).native_pdf,
                preset.native_pdf_providers.contains(&provider.id),
                "{}/{}",
                preset.id,
                provider.id
            );
        }
    }
    assert!(!copy("openrouter").dialect_for("m", None).native_pdf);
    let mut custom = copy("custom");
    custom.preset.clear();
    assert!(!custom.dialect_for("m", None).native_pdf);
    assert!(serde_json::from_value::<Dialect>(serde_json::json!({"nativePdf": true})).is_err());
    let (_, anthropic) = FILES.iter().find(|(file, _)| *file == "anthropic").unwrap();
    let wrong = anthropic.replace(
        r#"nativePdfProviders = ["anthropic"]"#,
        r#"nativePdfProviders = ["nobody"]"#,
    );
    assert!(parse("anthropic", &wrong).is_err());
}

#[test]
fn open_router_is_the_first_key_after_sign_ins_and_upgrades_in_place() {
    let first_key = presets()
        .iter()
        .find(|p| p.connect == Connect::Key)
        .unwrap();
    assert_eq!(first_key.id, "openrouter");
    assert_eq!(first_key.key_url, "https://openrouter.ai/keys");
    let saved = r#"
        id = "work"
        preset = "openrouter"
        api = "chat"
        baseUrl = "https://openrouter.ai/api/v1/"
        credential = "env:WORK_KEY"
    "#;
    let older: Provider = toml::from_str(saved).unwrap();
    let mut providers = vec![older.clone()];
    settle(&mut providers, Source::Saved, |_| true);
    assert_eq!(providers, std::slice::from_ref(&older));
    for mut provider in [older, copy("openrouter")] {
        let before = toml::to_string(&provider).unwrap();
        assert_eq!(
            provider.models_url().as_deref(),
            Some("https://openrouter.ai/api/v1/models/user")
        );
        let dialect = provider.dialect_for("vendor/model:thinking", None);
        assert!(dialect.open_router && dialect.chat_cache_key && dialect.progress_keepalives);
        assert!(
            serde_json::to_value(dialect)
                .unwrap()
                .get("openRouter")
                .is_none()
        );
        assert_eq!(toml::to_string(&provider).unwrap(), before);
        provider.base_url = "https://example.com/api/v1".into();
        assert!(!provider.dialect_for("vendor/model", None).open_router);
        assert_eq!(provider.models_url(), None);
    }
    let mut custom = copy("custom");
    custom.base_url = copy("openrouter").base_url;
    assert!(!custom.dialect_for("vendor/model", None).open_router);
}

/// A preset's `chatCacheKey` reaches the requests of every provider it made,
/// one saved before it was set too, and never the configuration Settings
/// saves: an older build's dialect refuses a key it does not know, so a
/// saved `chatCacheKey` would fail its whole configuration after a
/// rollback.
#[test]
fn a_preset_s_chat_cache_key_reaches_its_providers_but_never_their_saved_config() {
    for id in ["openrouter", "fireworks", "cerebras"] {
        let template = copy(id);
        assert!(preset(id).unwrap().chat_cache_key, "{id}");
        assert!(template.dialect_for("m", None).chat_cache_key, "{id}");
        // Settings saves the template as it is, here as TOML and as the
        // JSON a client sends.
        let saved = toml::to_string(&template).unwrap();
        assert!(!saved.contains("chatCacheKey"), "{id}: {saved}");
        let sent = serde_json::to_string(&template).unwrap();
        assert!(!sent.contains("chatCacheKey"), "{id}: {sent}");
        // What an older build saved, with no dialect at all, reads back
        // with the key on.
        let loaded: Provider = toml::from_str(&saved).unwrap();
        assert!(loaded.dialect_for("m", None).chat_cache_key, "{id}");
        let older: Provider = serde_json::from_value(serde_json::json!({
            "id": id, "preset": id, "api": "chat",
            "baseUrl": template.base_url, "credential": "none",
        }))
        .unwrap();
        assert!(older.dialect_for("m", None).chat_cache_key, "{id}");
    }
    // A provider no keyed preset made sends none, and a configuration that
    // names the flag in a dialect is refused, as it always was.
    assert!(!copy("groq").dialect_for("m", None).chat_cache_key);
    let mut custom = copy("custom");
    custom.preset.clear();
    assert!(!custom.dialect_for("m", None).chat_cache_key);
    assert!(serde_json::from_value::<Dialect>(serde_json::json!({"chatCacheKey": true})).is_err());
}

/// A preset's `progress_keepalive_owners` reaches only matching owners (or
/// providers restricted solely to those owners) and never appears in saved
/// provider configuration, so rollbacks to older builds keep loading cleanly.
#[test]
fn progress_keepalive_owners_reach_only_matching_owners_and_never_saved_config() {
    let keepalive_presets: Vec<&Preset> = presets()
        .iter()
        .filter(|preset| !preset.progress_keepalive_owners.is_empty())
        .collect();
    assert!(
        !keepalive_presets.is_empty(),
        "expected at least one preset with progressKeepaliveOwners"
    );
    for entry in keepalive_presets {
        let provider = entry
            .providers
            .iter()
            .find(|provider| provider.api == Api::Responses)
            .expect("preset with progressKeepaliveOwners should have a Responses provider");
        for owner in &entry.progress_keepalive_owners {
            assert!(
                provider.dialect_for("m", Some(owner)).progress_keepalives,
                "{}: owner {owner} should enable progress_keepalives",
                entry.id
            );
        }
        assert!(
            !provider
                .dialect_for("m", Some("openai"))
                .progress_keepalives,
            "{}: non-listed owner must not enable progress_keepalives",
            entry.id
        );
        assert!(
            !provider.dialect_for("m", Some("meta")).progress_keepalives,
            "{}: non-listed owner must not enable progress_keepalives",
            entry.id
        );
        let saved = toml::to_string(provider).unwrap();
        assert!(!saved.contains("progressKeepalive"), "{saved}");
        let sent = serde_json::to_string(provider).unwrap();
        assert!(!sent.contains("progressKeepalive"), "{sent}");
    }
    assert!(
        !copy("openai")
            .dialect_for("gpt-5", None)
            .progress_keepalives
    );
    assert!(
        serde_json::from_value::<Dialect>(serde_json::json!({"progressKeepalives": true})).is_err()
    );
}

/// A preset's `searchToolOwners` reaches those owners' models, on a provider
/// limited to them without a listing, and never a saved configuration.
#[test]
fn search_tool_owners_reach_only_their_models_and_never_saved_config() {
    let named = presets()
        .iter()
        .filter(|p| !p.search_tool_owners.is_empty());
    let mut checked = 0;
    for entry in named {
        for provider in &entry.providers {
            let limited = !provider.models.owned_by.is_empty()
                && (provider.models.owned_by.iter())
                    .all(|owner| entry.search_tool_owners.contains(owner));
            let unlisted = provider.dialect_for("m", None).prefers_search_tool;
            assert_eq!(unlisted, limited, "{}", provider.id);
            assert_eq!(
                provider.dialect_for("m", None).hosted_search,
                provider.dialect.hosted_search
            );
            for owner in &entry.search_tool_owners {
                assert!(provider.dialect_for("m", Some(owner)).prefers_search_tool);
            }
            assert!(
                !provider
                    .dialect_for("m", Some("openai"))
                    .prefers_search_tool
            );
            let saved = toml::to_string(provider).unwrap();
            assert!(!saved.contains("prefersSearchTool"), "{saved}");
            let sent = serde_json::to_string(provider).unwrap();
            assert!(!sent.contains("prefersSearchTool"), "{sent}");
            if !limited {
                continue;
            }
            checked += 1;
            // One an earlier build saved, then without its limit, whose
            // models' owners only the listing knows.
            let mut older: Provider = toml::from_str(&saved).unwrap();
            assert!(older.dialect_for("m", None).prefers_search_tool);
            assert!(!older.needs_preset_owner_lookup());
            older.models.owned_by.clear();
            assert!(!older.dialect_for("m", None).prefers_search_tool);
            assert!(older.needs_preset_owner_lookup());
        }
    }
    assert!(checked > 0);
    let flag = serde_json::json!({"prefersSearchTool": true});
    assert!(serde_json::from_value::<Dialect>(flag).is_err());
}

/// A preset's `preserveToolChoiceOnCompactionOwners` reaches only matching
/// owners (or providers restricted solely to those owners), applies to
/// providers saved before this build, and never appears in saved provider
/// configuration so rollbacks to older builds keep loading cleanly.
#[test]
fn preserve_tool_choice_on_compaction_owners_reach_only_matching_owners_and_never_saved_config() {
    let preserving_presets: Vec<&Preset> = presets()
        .iter()
        .filter(|preset| !preset.preserve_tool_choice_on_compaction_owners.is_empty())
        .collect();
    assert!(
        !preserving_presets.is_empty(),
        "expected at least one preset with preserveToolChoiceOnCompactionOwners"
    );
    for entry in preserving_presets {
        let provider = entry
            .providers
            .iter()
            .find(|provider| provider.api == Api::Responses)
            .expect(
                "preset with preserveToolChoiceOnCompactionOwners should have a Responses provider",
            );
        for owner in &entry.preserve_tool_choice_on_compaction_owners {
            let dialect = provider.dialect_for("moonshotai/Kimi-K3.1-Pro", Some(owner));
            assert!(
                dialect.preserve_tool_choice_on_compaction,
                "{}: owner {owner} should enable preserve_tool_choice_on_compaction",
                entry.id
            );
            assert!(
                dialect.inline_developer_as_user,
                "{}: owner {owner} should enable inline_developer_as_user",
                entry.id
            );
        }
        for other in [
            None,
            Some("openai"),
            Some("meta"),
            Some("anthropic"),
            Some("gemini"),
        ] {
            let dialect = provider.dialect_for("m", other);
            assert!(
                !dialect.preserve_tool_choice_on_compaction,
                "{}: owner {other:?} must not enable preserve_tool_choice_on_compaction",
                entry.id
            );
            assert!(
                !dialect.inline_developer_as_user,
                "{}: owner {other:?} must not enable inline_developer_as_user",
                entry.id
            );
        }
        let saved = toml::to_string(provider).unwrap();
        assert!(!saved.contains("preserveToolChoice"), "{saved}");
        assert!(!saved.contains("inlineDeveloperAsUser"), "{saved}");
        let sent = serde_json::to_string(provider).unwrap();
        assert!(!sent.contains("preserveToolChoice"), "{sent}");
        assert!(!sent.contains("inlineDeveloperAsUser"), "{sent}");
        // A provider saved by an older build without the flag still receives it on upgrade.
        let older: Provider = serde_json::from_value(serde_json::json!({
            "id": provider.id,
            "preset": entry.id,
            "api": "responses",
            "baseUrl": provider.base_url,
            "credential": "none",
        }))
        .unwrap();
        assert!(
            older.needs_preset_owner_lookup(),
            "{}: Responses provider with preset owner-scoped flags must look up model owner even with empty owner_dialects",
            entry.id
        );
        for non_responses in entry
            .providers
            .iter()
            .filter(|p| !matches!(p.api, Api::Responses | Api::Chat))
        {
            assert!(
                !non_responses.needs_preset_owner_lookup(),
                "{}: non-Responses/Chat provider {} must not trigger preset owner listing",
                entry.id,
                non_responses.id
            );
        }
        for owner in &entry.preserve_tool_choice_on_compaction_owners {
            let dialect = older.dialect_for("moonshotai/Kimi-K3.1-Pro", Some(owner));
            assert!(
                dialect.preserve_tool_choice_on_compaction,
                "{}: upgraded saved provider should preserve tool choice for {owner}",
                entry.id
            );
            assert!(
                dialect.inline_developer_as_user,
                "{}: upgraded saved provider should map inline developer messages for {owner}",
                entry.id
            );
        }
    }
    for non_preserving in [
        "openai",
        "anthropic",
        "google",
        "meta",
        "groq",
        "openrouter",
    ] {
        let dialect = copy(non_preserving).dialect_for("m", None);
        assert!(
            !dialect.preserve_tool_choice_on_compaction,
            "{non_preserving} must not preserve tool_choice on compaction"
        );
        assert!(
            !dialect.inline_developer_as_user,
            "{non_preserving} must not remap developer role"
        );
    }
    assert!(
        serde_json::from_value::<Dialect>(serde_json::json!({
            "preserveToolChoiceOnCompaction": true
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<Dialect>(serde_json::json!({
            "inlineDeveloperAsUser": true
        }))
        .is_err()
    );
}

/// The thinking levels Google's thinking guide lists for each Gemini model
/// (https://ai.google.dev/gemini-api/docs/thinking): Neon, Helium, and
/// Hydrogen think at `xhigh` too, the rest at most at `high`, and none above
/// `xhigh`.
pub(crate) const GEMINI_EFFORTS: [(&str, &[&str]); 6] = [
    ("gemini-4-neon", &["low", "medium", "high", "xhigh"]),
    ("gemini-helium", &["low", "medium", "high", "xhigh"]),
    ("gemini-4-hydrogen", &["low", "medium", "high", "xhigh"]),
    ("gemini-4-carbon", &["low", "medium", "high"]),
    ("gemini-4-argon", &["low", "medium", "high"]),
    ("gemini-3.8-flash", &["low", "medium", "high"]),
];

/// Every preset's provider that serves Gemini, on the Interactions API:
/// Google's own and the hosted gateway's.
pub(crate) fn gemini_templates() -> Vec<&'static Provider> {
    let templates: Vec<&Provider> = presets()
        .iter()
        .flat_map(|preset| &preset.providers)
        .filter(|provider| provider.api == Api::Interactions)
        .collect();
    assert!(templates.len() >= 2, "Google's and the hosted gateway's");
    templates
}

/// Each Gemini model takes the efforts its preset lists for it in place of
/// its provider's, also on a provider saved before the preset listed them,
/// and nothing of them reaches the configuration Settings saves: an older
/// build refuses a provider key it does not know. A provider set to take no
/// effort still takes none, and one no preset made takes its own dialect's.
#[test]
fn each_gemini_model_takes_the_efforts_google_lists_for_it() {
    for template in gemini_templates() {
        let what = &template.preset;
        for owner in [None, Some("gemini")] {
            for (model, efforts) in GEMINI_EFFORTS {
                assert_eq!(
                    template.dialect_for(model, owner).efforts,
                    efforts,
                    "{what} {model} {owner:?}"
                );
            }
        }
        // Settings saves the template as it is, here as TOML and as the
        // JSON a client sends: no model's efforts in it.
        let saved = toml::to_string(template).unwrap();
        assert!(!saved.contains("modelEfforts"), "{what}: {saved}");
        let sent = serde_json::to_string(template).unwrap();
        assert!(!sent.contains("modelEfforts"), "{what}: {sent}");
        // Read back, and as an older build saved it, it gives each model its
        // own all the same.
        let loaded: Provider = toml::from_str(&saved).unwrap();
        let older: Provider = serde_json::from_value(serde_json::json!({
            "id": template.id, "preset": template.preset, "api": "interactions",
            "baseUrl": template.base_url, "credential": "none",
            "dialect": {"efforts": ["low", "medium", "high"]},
        }))
        .unwrap();
        for provider in [&loaded, &older] {
            for (model, efforts) in GEMINI_EFFORTS {
                assert_eq!(
                    provider.dialect_for(model, None).efforts,
                    efforts,
                    "{what} {model}"
                );
            }
        }
        let mut none = template.clone();
        none.dialect.efforts.clear();
        assert!(
            none.dialect_for("gemini-4-neon", None).efforts.is_empty(),
            "{what}"
        );
        let mut custom = template.clone();
        custom.preset.clear();
        assert_eq!(
            custom.dialect_for("gemini-4-neon", None).efforts,
            template.dialect.efforts,
            "{what}"
        );
    }
    // Model efforts are a preset's, never a provider's own key.
    let named = serde_json::json!({
        "id": "google", "api": "interactions", "baseUrl": "https://example.com/v1beta",
        "credential": "none", "modelEfforts": {"gemini-4-neon": ["xhigh"]},
    });
    assert!(serde_json::from_value::<Provider>(named).is_err());
}

fn hosted() -> Provider {
    Provider::new(
        "hosted",
        Api::Responses,
        "https://hosted.example/v1",
        Credential::Session("hosted".into()),
    )
}

#[test]
fn a_config_naming_no_providers_settles_to_the_defaults_set_up_here() {
    let mut providers = vec![hosted()];
    settle(
        &mut providers,
        Source::Defaults,
        set_up_with(&["ANTHROPIC_API_KEY"], &["chatgpt"]),
    );
    // A ChatGPT account signed in when River Pilot still started everyone with
    // ChatGPT keeps it.
    let expected: Vec<&str> = chatgpt().into_iter().chain(["anthropic"]).collect();
    assert_eq!(ids(&providers), expected);
    settle(&mut providers, Source::Defaults, set_up_with(&[], &[]));
    assert!(providers.is_empty());
    // Providers a caller gives, or the file saves, are kept as they are,
    // set up or not: a saved row is the user's to remove.
    for source in [Source::Given, Source::Saved] {
        let mut kept = vec![copy("openai"), copy("anthropic"), copy("google"), hosted()];
        settle(&mut kept, source, set_up_with(&[], &[]));
        assert_eq!(ids(&kept), ["openai", "anthropic", "google", "hosted"]);
    }
}

#[test]
fn a_vendor_sign_in_is_compiled_in_only_where_the_build_names_it() {
    assert_eq!(
        preset("chatgpt").is_some(),
        cfg!(river_pilot_chatgpt_sign_in)
    );
    assert!(preset("claude").is_none());
    // Signing in to a hosted service of one's own stays in every build.
    assert!(presets().iter().any(|preset| preset.first_run));
    for preset in presets() {
        assert!(
            build_settings::preset_included(
                if cfg!(river_pilot_chatgpt_sign_in) {
                    "openai"
                } else {
                    ""
                },
                &preset.id
            ),
            "{}",
            preset.id
        );
    }
}

#[test]
fn provider_sign_in_names_only_known_sign_ins() {
    use build_settings::{preset_included, provider_sign_in, signs_in};
    assert_eq!(provider_sign_in("openai"), Ok(()));
    for bad in [
        "anthropic",
        "openai,anthropic",
        "anthropic, openai",
        "chatgpt",
        "openai,",
        "openai;anthropic",
        "OpenAI",
        "openai,claude",
    ] {
        assert!(provider_sign_in(bad).is_err(), "{bad}");
    }
    assert!(signs_in("openai", "openai"));
    assert!(!signs_in("", "openai"));
    // A plain build compiles in no vendor sign-in preset, and every other.
    for (value, chatgpt) in [("", false), ("openai", true)] {
        assert_eq!(preset_included(value, "chatgpt"), chatgpt, "{value}");
        assert!(preset_included(value, "openai"), "{value}");
        assert!(preset_included(value, "anthropic"), "{value}");
        assert!(preset_included(value, "custom"), "{value}");
    }
}

#[test]
fn references_split_only_at_a_configured_provider() {
    let providers = vec![
        Provider::new(
            "openrouter",
            Api::Chat,
            "https://openrouter.example/v1",
            Credential::None,
        ),
        Provider::new(
            "local",
            Api::Chat,
            "http://127.0.0.1:1/v1",
            Credential::None,
        ),
    ];
    let (provider, model) = split(&providers, "openrouter/vendor/model-1").unwrap();
    assert_eq!(
        (provider.id.as_str(), model),
        ("openrouter", "vendor/model-1")
    );
    assert!(split(&providers, "vendor/model-1").is_none());
    assert!(split(&providers, "local/").is_none());
    assert!(split(&providers, "plain-model").is_none());
}

#[test]
fn listings_filter_by_owner_and_prefix() {
    let source = ModelSource {
        except_owned_by: vec!["vendor-b".into()],
        ..ModelSource::default()
    };
    assert!(source.keeps("a", Some("vendor-a")));
    assert!(source.keeps("a", None));
    assert!(!source.keeps("b", Some("vendor-b")));
    let source = ModelSource {
        owned_by: vec!["vendor-b".into()],
        prefixes: vec!["fam-".into()],
        ..ModelSource::default()
    };
    assert!(source.keeps("fam-1", Some("vendor-b")));
    assert!(!source.keeps("other-1", Some("vendor-b")));
    assert!(!source.keeps("fam-1", None));
    assert!(ModelSource::default().listed());
    let fixed = ModelSource {
        fixed: vec!["m".into()],
        ..ModelSource::default()
    };
    assert!(!fixed.listed());
}

#[test]
fn owner_dialects_and_scopes() {
    let mut provider = Provider::new(
        "relay",
        Api::Responses,
        "https://relay.example/v1",
        Credential::None,
    );
    provider.owner_dialects.insert(
        "weights".into(),
        Dialect {
            reasoning_text: true,
            ..Dialect::default()
        },
    );
    assert_eq!(provider.dialect_for("m", None).reasoning_scope, "relay");
    assert_eq!(
        provider.dialect_for("m", Some("vendor")).reasoning_scope,
        "relay"
    );
    let owned = provider.dialect_for("m", Some("weights"));
    assert!(owned.reasoning_text);
    assert_eq!(owned.reasoning_scope, "relay:weights");
    provider.dialect.reasoning_scope = "shared".into();
    assert_eq!(provider.dialect_for("m", None).reasoning_scope, "shared");
}

/// A provider saved before its preset named an owner's dialect gets that
/// dialect from the preset; one saved with its own keeps it.
#[test]
fn a_saved_provider_inherits_its_preset_s_owner_dialect_unless_it_has_its_own() {
    let (template, owner) = presets()
        .iter()
        .flat_map(|preset| &preset.providers)
        .find_map(|provider| {
            provider
                .owner_dialects
                .iter()
                .find(|(_, dialect)| dialect.reasoning_text)
                .map(|(owner, _)| (provider.clone(), owner.clone()))
        })
        .expect("a preset gives an owner a reasoning-text dialect");
    let mut saved = template.clone();
    saved.owner_dialects.clear();
    let inherited = saved.dialect_for("m", Some(&owner));
    assert!(inherited.reasoning_text);
    assert_eq!(inherited.reasoning_scope, format!("{}:{owner}", saved.id));
    assert!(saved.needs_preset_owner_lookup());
    saved
        .owner_dialects
        .insert(owner.clone(), Dialect::default());
    assert!(!saved.dialect_for("m", Some(&owner)).reasoning_text);
    let mut custom = template;
    custom.preset.clear();
    custom.owner_dialects.clear();
    assert!(!custom.dialect_for("m", Some(&owner)).reasoning_text);
    assert!(!custom.needs_preset_owner_lookup());
}

#[test]
fn invalid_providers_are_refused() {
    let good = Provider::new(
        "ok-1",
        Api::Chat,
        "https://example.com/v1",
        Credential::None,
    );
    for (id, base_url) in [
        ("Upper", "https://example.com/v1"),
        ("has/slash", "https://example.com/v1"),
        ("", "https://example.com/v1"),
        ("-lead", "https://example.com/v1"),
        ("ok", "ftp://example.com"),
        ("ok", "not a url"),
    ] {
        let provider = Provider {
            id: id.into(),
            base_url: base_url.into(),
            ..good.clone()
        };
        assert!(provider.validate().is_err(), "{id} {base_url}");
    }
    let mut reserved = good.clone();
    reserved.dialect.reasoning_scope = "gemini".into();
    assert!(reserved.validate().is_err());
    let error = validate(&[good.clone(), good]).unwrap_err().to_string();
    assert!(error.contains("more than once"), "{error}");
}

/// Every preset file, whatever this build compiles in, by file stem.
fn preset_files() -> Vec<(String, String)> {
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("presets");
    let mut files: Vec<_> = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "toml")
        })
        .map(|path| {
            let stem = path.file_stem().unwrap().to_str().unwrap().to_owned();
            (stem, std::fs::read_to_string(&path).unwrap())
        })
        .collect();
    files.sort();
    files
}

#[test]
fn every_preset_but_custom_has_its_mark_marked_with_its_licence() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let reuse = std::fs::read_to_string(root.join("REUSE.toml"))
        .unwrap()
        .replace("\r\n", "\n");
    assert!(
        reuse.contains("path = \"crates/core/presets/*.toml\"\nprecedence = \"aggregate\""),
        "REUSE.toml reads the snippets in every preset file"
    );
    for (file, text) in preset_files() {
        let preset = parse(&file, &text).unwrap();
        if preset.connect == Connect::Custom {
            assert!(preset.icon.is_empty(), "{file}: Settings draws a server");
            continue;
        }
        assert!(!preset.icon.is_empty(), "{file}: no icon");
        // The icon line sits in a snippet that names its holder and its
        // licence, whose text is in LICENSES/, and REUSE.toml reads the
        // snippet: the file's annotation aggregates what the file says.
        let lines: Vec<&str> = text.lines().collect();
        let line = lines
            .iter()
            .position(|line| line.starts_with("icon = "))
            .unwrap();
        assert_eq!(lines.get(line + 1), Some(&"# SPDX-SnippetEnd"), "{file}");
        let begin = lines[..line]
            .iter()
            .rposition(|line| *line == "# SPDX-SnippetBegin")
            .unwrap_or_else(|| panic!("{file}: the icon is in no snippet"));
        let snippet = &lines[begin + 1..line];
        assert!(
            snippet.iter().any(|line| line
                .strip_prefix("# SPDX-SnippetCopyrightText: ")
                .is_some_and(|holder| !holder.trim().is_empty())),
            "{file}: the snippet names no holder"
        );
        let licence = snippet
            .iter()
            .find_map(|line| line.strip_prefix("# SPDX-License-Identifier: "))
            .unwrap_or_else(|| panic!("{file}: the snippet names no licence"));
        assert!(
            ["CC0-1.0", "MIT", "LicenseRef-Provider-Mark"].contains(&licence),
            "{file}: {licence}"
        );
        assert!(root.join(format!("LICENSES/{licence}.txt")).is_file());
    }
}

#[test]
fn an_icon_is_one_path_on_the_grid_and_nothing_else() {
    for good in [
        "",
        "M0 0h24v24H0z",
        "M.5.5l3 4 2-1Z",
        // Implicit linetos after a moveto, and numbers run together.
        "M1 1 2 2 3 1.5 1e1 1E+1l1-1-1-1z",
        // An arc's flags run into its next number.
        "M23.197 4.503A6 6 0 0015 2.307a5.973 5.973 0 00-2.995 4.933z",
        "M12 2c-3.853-.035-7 3-7.036 6.781S8 16 12 16q2 0 3 1t1 1z",
        // Commas between numbers, spaces anywhere, closepaths in a row.
        " M1,1 L2 , 2 A6,6,0,0,1,15,2 Z z ",
    ] {
        path_data(good).unwrap_or_else(|error| panic!("{good:?}: {error:#}"));
    }
    for (bad, why) in [
        ("L1 1", "starts with a moveto"),
        ("1 1", "starts with a moveto"),
        ("M1 1L3", "takes more numbers"),
        ("M1 1L3Z", "takes more numbers"),
        ("M1 1C1 2 3 4 5", "takes more numbers"),
        ("M1 1Z 3 3", "takes no numbers"),
        // A command named without a whole set of numbers.
        ("M", "takes more numbers"),
        ("MZ", "takes more numbers"),
        ("ML1 1", "takes more numbers"),
        ("M1 1L", "takes more numbers"),
        ("M1 1A Z", "takes more numbers"),
        ("M1 1C L3 3", "takes more numbers"),
        // A comma anywhere but between two numbers.
        (",M1 1", "comma stands only between two numbers"),
        ("M1,,1", "comma stands only between two numbers"),
        ("M1 1L2 2,", "comma stands only between two numbers"),
        ("M1 1,L2 2", "comma stands only between two numbers"),
        ("M,1 1", "comma stands only between two numbers"),
        // A number too large to be one, wherever it stands.
        ("M1 1C1e999 2 3 4 5 5", "out of range"),
        ("M1 1X2 2", "no path command"),
        ("M1 1L2 2\"/><script>", "number is wanted"),
        ("M1 1L.", "number is wanted"),
        ("M1 1L2e 2", "exponent is wanted"),
        ("M1 1A6 6 0 2 0 5 5", "flags are 0 or 1"),
        // A mark left on the grid its site draws it on.
        ("M51 90h1v1z", "outside the 24×24 grid"),
        ("M1 1l30 0", "outside the 24×24 grid"),
        ("M1 1H-1", "outside the 24×24 grid"),
    ] {
        let error = format!("{:#}", path_data(bad).unwrap_err());
        assert!(error.contains(why), "{bad:?}: {error}");
    }
}

#[test]
fn gateway_flag_stays_on_presets_and_classify_route_covers_all_paths() {
    use river_pilot_harness::{RouteKind, Routing};

    // Gateway presets carry `gateway = true`, never serialized into saved Provider configs.
    let openrouter = preset("openrouter").unwrap();
    assert!(openrouter.gateway);
    let saved = toml::to_string(&openrouter.providers[0]).unwrap();
    assert!(!saved.contains("gateway"), "{saved}");
    assert!(
        presets()
            .iter()
            .any(|preset| preset.gateway && preset.connect == Connect::SignIn),
        "hosted sign-in gateway preset declares gateway = true"
    );
    for direct_id in ["anthropic", "openai", "google"] {
        assert!(!preset(direct_id).unwrap().gateway, "{direct_id}");
    }

    let routing_at = |url: &str| Routing {
        base_url: url.into(),
        ..Routing::default()
    };

    // Direct vendor preset stays Direct even on loopback mock URLs unless gateway headers exist.
    let anthropic = copy("anthropic");
    assert_eq!(
        classify_route(&anthropic, &routing_at("https://api.anthropic.com/v1")),
        RouteKind::Direct
    );
    assert_eq!(
        classify_route(&anthropic, &routing_at("http://127.0.0.1:8080/v1")),
        RouteKind::Direct
    );
    let mut proxied = routing_at("https://proxy.example/v1");
    proxied
        .headers
        .insert("x-gateway-upstream".into(), "vendor".into());
    assert_eq!(classify_route(&anthropic, &proxied), RouteKind::Gateway);

    // Gateway preset classifies as Gateway even when tested on loopback.
    assert_eq!(
        classify_route(&copy("openrouter"), &routing_at("http://127.0.0.1:9000/v1")),
        RouteKind::Gateway
    );

    // Local presets classify as Local.
    assert_eq!(
        classify_route(&copy("ollama"), &routing_at("http://localhost:11434/v1")),
        RouteKind::Local
    );

    // Custom provider: loopback -> Local, owner_dialects / x-gateway-* -> Gateway, remote -> Direct.
    let mut custom = Provider::new(
        "custom-srv",
        Api::Chat,
        "http://127.0.0.1:8000/v1",
        Credential::None,
    );
    assert_eq!(
        classify_route(&custom, &routing_at("http://127.0.0.1:8000/v1")),
        RouteKind::Local
    );
    assert_eq!(
        classify_route(&custom, &routing_at("http://[::1]:8000/v1")),
        RouteKind::Local
    );
    assert_eq!(
        classify_route(&custom, &routing_at("http://sub.localhost:8000/v1")),
        RouteKind::Local
    );
    assert_eq!(
        classify_route(&custom, &routing_at("https://api.custom.example/v1")),
        RouteKind::Direct
    );
    assert_eq!(classify_route(&custom, &proxied), RouteKind::Gateway);
    custom
        .owner_dialects
        .insert("vendor".into(), Dialect::default());
    assert_eq!(
        classify_route(&custom, &routing_at("https://api.custom.example/v1")),
        RouteKind::Gateway
    );
}

/// Only a preset's own sign-in, at its own server, has its appeal page.
#[test]
fn an_appeal_page_belongs_to_its_preset_s_own_sign_in() {
    let appealing: Vec<_> = presets()
        .iter()
        .filter(|preset| !preset.appeal_url.is_empty())
        .collect();
    assert!(!appealing.is_empty());
    for preset in appealing {
        let oauth = preset.oauth.as_ref().expect("a sign-in preset");
        let page = appeal_page(&oauth.issuer, &oauth.client_id);
        assert_eq!(page, Some(preset.appeal_url.as_str()));
        assert_eq!(appeal_page(&oauth.issuer, "another-client"), None);
        assert_eq!(appeal_page("https://svc.example", &oauth.client_id), None);
    }
}

#[test]
fn sharing_trace_headers_belong_only_to_the_hosted_sharing_preset_and_validate() {
    let with_trace: Vec<&Preset> = presets()
        .iter()
        .filter(|preset| {
            preset.sharing.as_ref().is_some_and(|s| {
                !s.trace_header.is_empty()
                    || !s.no_trace_response_header.is_empty()
                    || !s.trace_state_response_header.is_empty()
            })
        })
        .collect();
    assert_eq!(with_trace.len(), 1);
    let hosted = with_trace[0];
    assert!(hosted.first_run && hosted.oauth.is_some());
    let sharing = hosted.sharing.as_ref().unwrap();
    assert_eq!(sharing.trace_header, "x-river-pilot-trace");
    assert_eq!(sharing.no_trace_response_header, "x-river-pilot-no-trace");
    assert_eq!(
        sharing.trace_state_response_header,
        "x-river-pilot-trace-state"
    );
    // Trace header names stay out of serialized preset JSON sent to windows.
    let sent = serde_json::to_value(hosted).unwrap();
    assert!(sent["sharing"].get("traceHeader").is_none(), "{sent}");
    assert!(
        sent["sharing"].get("noTraceResponseHeader").is_none(),
        "{sent}"
    );
    assert!(
        sent["sharing"].get("traceStateResponseHeader").is_none(),
        "{sent}"
    );
    // Every other built-in preset (third-party, custom, wallet-only) has none.
    for other in presets().iter().filter(|p| p.id != hosted.id) {
        assert!(
            other.sharing.as_ref().is_none_or(|s| {
                s.trace_header.is_empty()
                    && s.no_trace_response_header.is_empty()
                    && s.trace_state_response_header.is_empty()
            }),
            "unexpected trace headers on preset {}",
            other.id
        );
    }

    let make = |extra: &str| {
        format!(
            r#"
id = "good"
name = "Good"
description = "Test sharing preset"
connect = "sign-in"
signIn = "good"

[oauth]
name = "Good"
issuer = "https://example.com"
clientId = "c"

[sharing]
url = "https://example.com/v1/account/sharing"
{extra}

[[providers]]
id = "good"
name = "Good"
api = "responses"
baseUrl = "https://example.com/v1"
auth = "bearer"
credential = "session:good"
"#
        )
    };
    assert!(parse("good", &make("")).is_ok());
    assert!(
        parse(
            "good",
            &make(
                "traceHeader = \"x-example-trace\"\nnoTraceResponseHeader = \"x-example-no-trace\"\ntraceStateResponseHeader = \"x-example-trace-state\""
            )
        )
        .is_ok()
    );
    // Half-configured or uppercase header names are rejected.
    assert!(parse("good", &make("traceHeader = \"x-example-trace\"")).is_err());
    assert!(
        parse(
            "good",
            &make("noTraceResponseHeader = \"x-example-no-trace\"")
        )
        .is_err()
    );
    assert!(
        parse(
            "good",
            &make("traceStateResponseHeader = \"x-example-trace-state\"")
        )
        .is_err()
    );
    assert!(
        parse(
            "good",
            &make(
                "traceHeader = \"x-example-trace\"\nnoTraceResponseHeader = \"x-example-no-trace\""
            )
        )
        .is_err()
    );
    assert!(
        parse(
            "good",
            &make(
                "traceHeader = \"X-Example-Trace\"\nnoTraceResponseHeader = \"x-example-no-trace\"\ntraceStateResponseHeader = \"x-example-trace-state\""
            )
        )
        .is_err()
    );
}
