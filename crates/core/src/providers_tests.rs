use super::*;
use crate::{
    app::{Events, Install, NoopPlatform},
    config::ModelInfo,
    provider::ModelSource,
};
use fs_err::os::unix::fs::OpenOptionsExt;
use river_pilot_harness::{AuthScheme, Credential};
use std::io::Write;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};

/// `resolve_in` with no configured providers, as the nickname rules were
/// written before providers.
fn resolve_preferring(
    name: &str,
    listed: &[String],
    preferred: Option<&str>,
) -> Result<Option<String>> {
    resolve_in(name, listed, &[], preferred)
}

#[test]
fn model_nicknames_keep_exact_ids_and_unique_fragments() {
    let listed = ["claude-fable-5", "claude-fable-5-1", "gpt-6-astra"].map(str::to_owned);
    for (name, expected) in [
        ("claude-fable-5", "claude-fable-5"),
        ("claude-fable-5-1", "claude-fable-5-1"),
        ("astra", "gpt-6-astra"),
        ("ASTRA", "gpt-6-astra"),
        ("Fable", "claude-fable-5-1"),
    ] {
        assert_eq!(
            resolve_model(name, &listed).unwrap().as_deref(),
            Some(expected)
        );
    }
    assert_eq!(resolve_model("missing", &listed).unwrap(), None);
    assert_eq!(resolve_model("astra", &[]).unwrap(), None);
}

#[test]
fn model_nicknames_select_the_latest_numeric_version_in_any_list_order() {
    for (name, ids, expected) in [
        (
            "fable",
            vec!["claude-fable-5", "claude-fable-5-1"],
            "claude-fable-5-1",
        ),
        (
            "model",
            vec!["model-5-1-2", "model-5-1-10", "model-5-1"],
            "model-5-1-10",
        ),
        (
            "model",
            vec!["model-5-10", "model-6", "model-5-99"],
            "model-6",
        ),
        (
            "model",
            vec!["model-4.1", "model-4.10", "model-4.2"],
            "model-4.10",
        ),
        ("model", vec!["model-4.1-2", "model-4-1.10"], "model-4-1.10"),
        (
            "model",
            vec!["model-2025-10-01", "model-2025-9-30", "model-2024-12-31"],
            "model-2025-10-01",
        ),
        ("model", vec!["model-1", "MODEL-2"], "MODEL-2"),
        ("odel", vec!["model", "model-1"], "model-1"),
        ("model", vec!["model-0002", "model-10"], "model-10"),
        (
            "model",
            vec!["model-18446744073709551616", "model-9"],
            "model-18446744073709551616",
        ),
        ("model", vec!["model-1.0", "model-1-0"], "model-1.0"),
        (
            "astra",
            vec!["gpt-6-astra", "gpt-6.2-astra", "gpt-6.1-astra"],
            "gpt-6.2-astra",
        ),
        (
            "sol",
            vec!["gpt-5.6-sol", "gpt-6.2-sol", "gpt-6-sol", "gpt-6.1-sol"],
            "gpt-6.2-sol",
        ),
        // A trailing revision of a release still outranks the release.
        (
            "2.0-flash-lite",
            vec!["gemini-2.0-flash-lite", "gemini-2.0-flash-lite-001"],
            "gemini-2.0-flash-lite-001",
        ),
    ] {
        let mut listed: Vec<String> = ids.into_iter().map(str::to_owned).collect();
        for _ in 0..2 {
            assert_eq!(
                resolve_model(name, &listed).unwrap().as_deref(),
                Some(expected),
                "{listed:?}"
            );
            listed.reverse();
        }
    }
}

#[test]
fn the_configured_reviewer_wins_among_versions_of_its_family() {
    let listed = [
        "gpt-6-astra",
        "gpt-6.2-astra",
        "gpt-5.5",
        "claude-fable-5-1",
    ]
    .map(str::to_owned);
    for (name, preferred, expected) in [
        ("astra", Some("gpt-6-astra"), "gpt-6-astra"),
        ("ASTRA", Some("gpt-6-astra"), "gpt-6-astra"),
        ("astra", Some("gpt-6.2-astra"), "gpt-6.2-astra"),
        ("astra", None, "gpt-6.2-astra"),
        // A reviewer of another family leaves the latest.
        ("astra", Some("claude-fable-5-1"), "gpt-6.2-astra"),
        // An exact ID is never redirected.
        ("gpt-6.2-astra", Some("gpt-6-astra"), "gpt-6.2-astra"),
    ] {
        assert_eq!(
            resolve_preferring(name, &listed, preferred)
                .unwrap()
                .as_deref(),
            Some(expected),
            "{name} with {preferred:?}"
        );
    }
    // Across families the reviewer settles nothing, and each suggested
    // fragment selects the model it is offered for under the same rule.
    let preferred = Some("gpt-6-astra");
    let error = resolve_preferring("gpt", &listed, preferred)
        .unwrap_err()
        .to_string();
    assert!(error.contains("ambiguous"), "{error}");
    for id in matching_models("gpt", &listed) {
        let nickname = shortest_nickname(id, &listed, preferred);
        assert!(error.contains(&format!("{nickname:?} for {id}")), "{error}");
        assert_eq!(
            resolve_preferring(nickname, &listed, preferred)
                .unwrap()
                .as_deref(),
            Some(id),
            "{nickname:?}"
        );
    }
}

#[tokio::test]
async fn nicknames_follow_the_configured_reviewer_but_newest_does_not() {
    let catalog = Catalog::default();
    let models: Vec<Value> = [
        "gpt-6-astra",
        "gpt-6.2-astra",
        "claude-fable-5-1",
        "claude-fable-5-2",
    ]
    .map(|id| json!({"id": id}))
    .to_vec();
    let mut config = Config::default();
    catalog.relist(&config, &models, &[]).await;
    for (reviewer, astra, fable) in [
        ("gpt-6-astra", "gpt-6-astra", "claude-fable-5-2"),
        // Switching the reviewer in Settings moves the nickname with it.
        ("gpt-6.2-astra", "gpt-6.2-astra", "claude-fable-5-2"),
        // A reviewer given as a nickname counts as what it resolves to.
        ("6-astra", "gpt-6-astra", "claude-fable-5-2"),
        ("claude-fable-5-1", "gpt-6.2-astra", "claude-fable-5-1"),
        // A reviewer that matches nothing leaves the latest.
        ("wonder", "gpt-6.2-astra", "claude-fable-5-2"),
    ] {
        config.review.model = reviewer.to_owned();
        assert_eq!(
            catalog.resolve(&config, "astra").await.unwrap().as_deref(),
            Some(astra),
            "astra with reviewer {reviewer}"
        );
        assert_eq!(
            catalog.resolve(&config, "fable").await.unwrap().as_deref(),
            Some(fable),
            "fable with reviewer {reviewer}"
        );
        // The memory agent's upgrade looks for the newest regardless.
        assert_eq!(
            catalog.newest(&config, "fable").await.unwrap().as_deref(),
            Some("claude-fable-5-2")
        );
    }
}

#[test]
fn model_version_grammar_requires_complete_decimal_components() {
    for (id, family, version) in [
        ("model", "model", vec![""]),
        ("model-0", "model", vec![""]),
        ("model-004.01-0002", "model", vec!["4", "1", "2"]),
        ("model-2025-10-01", "model", vec!["2025", "10", "1"]),
        ("model-5beta", "model-5beta", vec![""]),
        ("model-5-beta", "model-5-beta", vec![""]),
        ("model-5.", "model-5.", vec![""]),
        ("model-5..1", "model-5..1", vec![""]),
        ("model-5-", "model-5-", vec![""]),
        ("model-5--1", "model-5-", vec!["1"]),
        ("model-5beta-2", "model-5beta", vec!["2"]),
        ("model-５", "model-５", vec![""]),
        ("-5", "-5", vec![""]),
    ] {
        assert_eq!(model_version(id), (family, version), "{id}");
    }
}

#[test]
fn newer_versions_read_trailing_then_embedded_versions() {
    for (current, newer, expected) in [
        ("claude-fable-5-1", "claude-fable-5-2", true),
        ("gemini-2.0-flash-lite", "gemini-2.0-flash-lite-001", true),
        ("gpt-6-astra", "gpt-6.2-astra", true),
        ("gpt-6.2-astra", "gpt-6-astra", false),
        ("gpt-6-astra", "gpt-6.2-astra-mini", false),
        ("gpt-6.2-astra", "GPT-6.2-astra", false),
    ] {
        assert_eq!(
            newer_version_of(current, newer),
            expected,
            "{current} -> {newer}"
        );
    }
}

#[test]
fn embedded_versions_need_one_numeric_middle_segment_and_no_trailing_version() {
    for (id, expected) in [
        ("gpt-6.2-astra", Some(("gpt-*-astra", vec!["6", "2"]))),
        ("gpt-6-astra-mini", Some(("gpt-*-astra-mini", vec!["6"]))),
        (
            "gemini-2.0-flash-lite",
            Some(("gemini-*-flash-lite", vec!["2", ""])),
        ),
        ("gemini-2.0-flash-lite-001", None),
        ("gpt-6.2-astra-2026-11-17", None),
        ("model-5-x-6-y", None),
        ("model-5", None),
        ("model-5-", None),
        ("-5-x", None),
        ("model", None),
    ] {
        let actual = embedded_version(id);
        assert_eq!(
            actual
                .as_ref()
                .map(|(family, version)| (family.as_ref(), version.clone())),
            expected,
            "{id}"
        );
    }
}

#[test]
fn model_nicknames_reject_cross_family_and_nonversion_suffix_matches() {
    for ids in [
        ["gpt-6-astra", "gpt-5-mini"],
        ["model-5", "model-5beta"],
        ["model-5", "model-5-beta"],
        ["model-5", "model-5..1"],
    ] {
        let listed = ids.map(str::to_owned);
        let name = if ids[0].starts_with("gpt") {
            "gpt"
        } else {
            "odel"
        };
        let error = resolve_model(name, &listed).unwrap_err().to_string();
        assert!(error.contains("ambiguous"), "{error}");
        for id in ids {
            assert!(error.contains(id), "{error}");
        }
    }
}

#[test]
fn ambiguous_model_nicknames_suggest_the_shortest_resolving_fragments() {
    for (name, ids) in [
        ("gpt", vec!["gpt-6-astra", "gpt-5-mini", "x6"]),
        (
            "model",
            vec!["model-a-1", "model-a-2", "model-b-1", "a", "b"],
        ),
        ("méta", vec!["méta-x-1", "méta-y-1"]),
    ] {
        let listed: Vec<String> = ids.into_iter().map(str::to_owned).collect();
        let error = resolve_model(name, &listed).unwrap_err().to_string();
        for id in matching_models(name, &listed) {
            let nickname = shortest_nickname(id, &listed, None);
            assert_eq!(
                resolve_model(nickname, &listed).unwrap().as_deref(),
                Some(id)
            );
            assert!(error.contains(&format!("{nickname:?} for {id}")), "{error}");
            let chars: Vec<char> = id.chars().collect();
            for length in 1..nickname.chars().count() {
                for fragment in chars.windows(length) {
                    let fragment: String = fragment.iter().collect();
                    assert_ne!(
                        latest_model(&matching_models(&fragment, &listed)),
                        Some(id),
                        "{fragment:?} is shorter than {nickname:?} for {id}"
                    );
                }
            }
        }
    }
}

#[test]
fn names_resolve_through_providers_in_their_configured_order() {
    let listed: Vec<String> = [
        "chatgpt/gpt-6-astra",
        "chatgpt/gpt-6.2-astra",
        "openai/gpt-6-astra",
        "openai/gpt-6.2-astra",
        "openai/gpt-5.5",
        "openrouter/vendor/model-1",
        "openrouter/gpt-5.5",
    ]
    .map(str::to_owned)
    .to_vec();
    let order = ["chatgpt", "openai", "openrouter"];
    for (name, expected) in [
        // A reference is kept as given.
        ("openai/gpt-6-astra", "openai/gpt-6-astra"),
        // An exact id goes to the first provider that lists it.
        ("gpt-6-astra", "chatgpt/gpt-6-astra"),
        ("gpt-5.5", "openai/gpt-5.5"),
        // A model id with a slash is an id, not a provider.
        ("vendor/model-1", "openrouter/vendor/model-1"),
        // A fragment resolves among the first provider with a match.
        ("astra", "chatgpt/gpt-6.2-astra"),
        ("model", "openrouter/vendor/model-1"),
        // A fragment under a provider stays with that provider.
        ("openai/astra", "openai/gpt-6.2-astra"),
        ("openrouter/5.5", "openrouter/gpt-5.5"),
    ] {
        assert_eq!(
            resolve_in(name, &listed, &order, None).unwrap().as_deref(),
            Some(expected),
            "{name}"
        );
    }
    // The reviewer's version wins within the provider a nickname lands on.
    assert_eq!(
        resolve_in("astra", &listed, &order, Some("chatgpt/gpt-6-astra"))
            .unwrap()
            .as_deref(),
        Some("chatgpt/gpt-6-astra")
    );
    assert_eq!(resolve_in("missing", &listed, &order, None).unwrap(), None);
    assert_eq!(
        resolve_in("openai/missing", &listed, &order, None).unwrap(),
        None
    );
    // Across families within one provider, the suggestions name it.
    let error = resolve_in("openai/gpt", &listed, &order, None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("ambiguous"), "{error}");
    assert!(error.contains("\"openai/"), "{error}");
}

struct ModelServer {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
    task: JoinHandle<()>,
}

impl ModelServer {
    async fn start(status: &str, headers: &str, body: &str) -> Self {
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
            body.len()
        );
        Self::respond(move |_| response.clone()).await
    }

    async fn respond(response: impl Fn(&str) -> String + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let task = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|part| part == b"\r\n\r\n") {
                    let count = timeout(Duration::from_secs(2), socket.read(&mut buffer))
                        .await
                        .unwrap()
                        .unwrap();
                    assert_ne!(count, 0);
                    request.extend_from_slice(&buffer[..count]);
                }
                let header_end = request
                    .windows(4)
                    .position(|part| part == b"\r\n\r\n")
                    .unwrap()
                    + 4;
                let headers = String::from_utf8_lossy(&request[..header_end]).into_owned();
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                while request.len() < header_end + length {
                    let count = timeout(Duration::from_secs(2), socket.read(&mut buffer))
                        .await
                        .unwrap()
                        .unwrap();
                    assert_ne!(count, 0);
                    request.extend_from_slice(&buffer[..count]);
                }
                let compressed = headers
                    .to_ascii_lowercase()
                    .contains("\r\ncontent-encoding: zstd\r\n");
                if compressed {
                    let body = zstd::decode_all(&request[header_end..]).unwrap();
                    request.truncate(header_end);
                    request.extend(body);
                }
                let request = String::from_utf8(request).unwrap();
                let response = response(&request);
                recorded.lock().push(request);
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        Self {
            base_url,
            requests,
            task,
        }
    }

    /// Lists `models`, each `(id, owned_by)`, and answers every inference
    /// request on any wire API with a short completed reply.
    async fn serving(models: &[(&str, &str)]) -> Self {
        Self::serving_or(models, Arc::default()).await
    }

    /// `serving`, but while `refusal` holds a whole HTTP response
    /// (`answer`), every inference request gets it instead.
    async fn serving_or(models: &[(&str, &str)], refusal: Arc<Mutex<Option<String>>>) -> Self {
        let listing = json!({"data": models
            .iter()
            .map(|(id, owner)| json!({"id": id, "owned_by": owner}))
            .collect::<Vec<_>>()})
        .to_string();
        Self::respond(move |request| {
            if let Some(refused) = refusal.lock().clone()
                && request.starts_with("POST ")
            {
                return refused;
            }
            let (content_type, body) = if request.starts_with("GET ") {
                ("application/json", listing.clone())
            } else {
                ("text/event-stream", completed(request))
            };
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: {content_type}\r\n\r\n{body}",
                body.len()
            )
        })
        .await
    }

    fn provider(&self, id: &str, api: Api) -> Provider {
        Provider::new(
            id,
            api,
            self.base_url.clone(),
            Credential::Token(format!("{id}-key")),
        )
    }

    /// The inference requests it received, as (head, body).
    fn posts(&self) -> Vec<(String, Value)> {
        self.requests
            .lock()
            .iter()
            .filter(|request| request.starts_with("POST "))
            .map(|request| {
                let (head, body) = request.split_once("\r\n\r\n").unwrap();
                (head.to_owned(), serde_json::from_str(body).unwrap())
            })
            .collect()
    }

    fn listings(&self) -> usize {
        self.requests
            .lock()
            .iter()
            .filter(|request| request.starts_with("GET "))
            .count()
    }
}

impl Drop for ModelServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A short completed reply in the wire API the request's path names.
fn completed(request: &str) -> String {
    let events: Vec<Value> = if request.starts_with("POST /v1/messages ") {
        vec![
            json!({"type":"message_start","message":{"id":"probe","usage":{}}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{}}),
            json!({"type":"message_stop"}),
        ]
    } else if request.starts_with("POST /v1/interactions ") {
        vec![
            json!({"event_type":"interaction.created","interaction":{"id":"probe"}}),
            json!({"event_type":"interaction.completed","interaction":{"id":"probe","status":"completed","usage":{}}}),
        ]
    } else if request.starts_with("POST /v1/chat/completions ") {
        return "data: {\"id\":\"probe\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_owned();
    } else {
        vec![json!({"type":"response.completed","response":{"id":"probe","output":[],"usage":{}}})]
    };
    events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

/// A whole HTTP response: `status` (such as `429 Too Many Requests`),
/// extra header lines, and a JSON body.
fn answer(status: &str, headers: &str, body: &Value) -> String {
    let body = body.to_string();
    format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n{headers}\r\n{body}",
        body.len()
    )
}

fn core_with(config: Config, account_ready: Option<bool>) -> (tempfile::TempDir, Core) {
    let root = tempfile::tempdir().unwrap();
    let core = core_in(root.path(), config, account_ready);
    (root, core)
}

/// A core with its data in `root`, holding a ChatGPT session file that is
/// signed in (`Some(true)`), needs signing in again (`Some(false)`), or is
/// not there.
fn core_in(root: &std::path::Path, config: Config, account_ready: Option<bool>) -> Core {
    if let Some(ready) = account_ready {
        fs_err::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(root.join("chatgpt-session.json"))
            .unwrap()
            .write_all(json!({
                "access_token":"test-access", "refresh_token":"test-refresh", "account_id":"test-account",
                "expires_at":u64::MAX, "requires_reauth":!ready, "email":null, "plan":null
            }).to_string().as_bytes())
            .unwrap();
    }
    let install = Install {
        root: root.into(),
        resource_dir: root.into(),
        system_config_dir: root.into(),
        version: "test".into(),
    };
    // Its store holds the lock a later start waits for (`next_start`).
    let store = crate::stop_all_tests::locked_store(root).unwrap();
    let state = Arc::new(State::new(install, store, config, None).unwrap());
    Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform))
}

fn config_with(providers: Vec<Provider>) -> Config {
    Config {
        providers,
        ..Config::default()
    }
}

#[tokio::test]
async fn a_listed_model_carries_the_offer_its_preset_s_service_gives() -> Result<()> {
    let hosted = crate::provider::presets()
        .iter()
        .find(|preset| preset.model_offer_field.is_some())
        .unwrap();
    let field = hosted.model_offer_field.clone().unwrap();
    let server = ModelServer::respond(move |_| {
        let model = |id: &str, offer: Value| json!({"id": id, (field.as_str()): offer});
        answer(
            "200 OK",
            "",
            &json!({"data": [
                model("promo", json!({
                    "badge": "Launch week",
                    "offer_label": "Free for 1 month",
                    "requires_trace_sharing": true,
                    "billing_mode": "included_with_payg",
                    "is_free": false,
                    "is_promo": true,
                    "promo_ends_at_ms": 1_798_761_600_000_i64,
                    "recorded": false,
                    "added_later": {"ignored": true},
                })),
                model("paid", json!({
                    "badge": null,
                    "offer_label": null,
                    "requires_trace_sharing": false,
                    "billing_mode": "payg",
                    "is_free": false,
                    "is_promo": false,
                })),
                model("newer-billing", json!({"badge": "Promo", "billing_mode": "barter"})),
                model("no-billing", json!({"badge": "Promo"})),
                model("malformed", json!("Promo")),
                {"id": "older-service"},
            ]}),
        )
    })
    .await;
    let mut provider = hosted.providers[0].clone();
    provider.models.url = Some(format!("{}/models", server.base_url));
    provider.credential = Credential::Token("fixture".into());
    // Not of the preset, though it reads the same listing with the same key.
    let mut other = provider.clone();
    other.id = "other".into();
    other.preset = String::new();
    let own = provider.id.clone();
    let promo = json!({
        "badge": "Launch week",
        "offerLabel": "Free for 1 month",
        "requiresTraceSharing": true,
        "billingMode": "included_with_payg",
        "isFree": false,
        "isPromo": true,
        "promoEndsAtMs": 1_798_761_600_000_i64,
        "recorded": false,
    });
    let paid = json!({
        "requiresTraceSharing": false,
        "billingMode": "payg",
        "isFree": false,
        "isPromo": false,
    });
    // One it cannot read is known to be there; an older service says nothing.
    let expected = BTreeMap::from([
        (format!("{own}/promo"), promo),
        (format!("{own}/paid"), paid),
        (format!("{own}/newer-billing"), Value::Null),
        (format!("{own}/no-billing"), Value::Null),
        (format!("{own}/malformed"), Value::Null),
    ]);
    for providers in [
        vec![provider.clone(), other.clone()],
        vec![other.clone(), provider.clone()],
    ] {
        let config = config_with(providers);
        let list = crate::app::models(&config, &Catalog::default(), false).await?;
        assert_eq!(list["errors"], json!([]));
        assert_eq!(list["models"].as_array().unwrap().len(), 12);
        // Phones are sent the same rows.
        let phone = crate::remote_control::phone_models(&config, list.clone());
        for list in [&list, &phone] {
            let offers: BTreeMap<String, Value> = list["models"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|row| Some((row["id"].as_str()?.into(), row.get("offer")?.clone())))
                .collect();
            assert_eq!(offers, expected);
        }
    }
    Ok(())
}

#[tokio::test]
async fn open_router_picker_and_runtime_share_the_account_catalog() -> Result<()> {
    let server = ModelServer::respond(|request| {
        assert!(request.starts_with("GET /v1/models/user "));
        assert!(!request.to_lowercase().contains("http-referer"));
        if !request.to_lowercase().contains("authorization: bearer fixture") {
            return answer("401 Unauthorized", "", &json!({"error":{"message":"Unauthorized"}}));
        }
        answer("200 OK", "", &json!({"data":[
            {"id":"vendor/model:batch", "endpoints":["/api/v1/batches"]},
            {"id":"vendor/model:free", "top_provider":{"context_length":32768}, "supported_parameters":["tools"], "architecture":{"input_modalities":["text","image"]}, "reasoning":{"supported_efforts":["high","medium","low"]}},
            {"id":"vendor/model:thinking", "context_length":64000, "top_provider":{"context_length":32000}, "supported_parameters":["reasoning"], "reasoning":{"mandatory":true,"supported_efforts":null}},
            {"id":"openrouter/auto"},
            {"id":"openrouter/auto-code", "endpoints":["/api/v1/chat/completions"]}
        ]}))
    }).await;
    let mut provider = crate::provider::preset("openrouter").unwrap().providers[0].clone();
    provider.id = "work".into();
    provider.models.url = Some(format!("{}/models/user", server.base_url));
    provider.credential = Credential::Token("bad-key".into());
    let catalog = Catalog::default();
    let check = crate::app::check_provider(&Config::default(), &catalog, json!(provider)).await?;
    assert!(check["error"].as_str().unwrap().contains("401"));
    provider.credential = Credential::Token("fixture".into());
    let check = crate::app::check_provider(&Config::default(), &catalog, json!(provider)).await?;
    assert_eq!(
        check["models"],
        json!([
            "vendor/model:free",
            "vendor/model:thinking",
            "openrouter/auto",
            "openrouter/auto-code"
        ])
    );
    let mut config = config_with(vec![provider]);
    let list = crate::app::models(&config, &catalog, false).await?;
    let id = "work/vendor/model:free";
    let row = list["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap();
    assert_eq!(row["defaultContextWindow"], 32768);
    let peer = crate::remote_control::phone_models(&config, json!({"models":[row]}));
    // Linked desktops and phones both receive the peer response.
    assert_eq!(peer["models"][0]["defaultContextWindow"], 32768);
    assert_eq!(
        peer["models"][0]["contextWindows"],
        json!([]),
        "a phone must not send a catalog default as an explicit tier"
    );
    assert_eq!(row["tools"], true);
    assert_eq!(row["images"], true);
    // Start a fresh listing but don't poll it to completion. A turn must
    // still use the last successful catalog while the response is in flight.
    let mut refresh = std::pin::pin!(catalog.models(&config.providers[0], true));
    assert!(futures_util::poll!(&mut refresh).is_pending());
    let route = catalog.route(&config, id).await?;
    assert_eq!(route.model, "vendor/model:free");
    assert_eq!(route.dialect.efforts, ["low", "medium", "high"]);
    assert_eq!(row["efforts"], json!(route.dialect.efforts));
    let mandatory = catalog.route(&config, "work/vendor/model:thinking").await?;
    assert_eq!(
        mandatory.dialect.efforts,
        ["minimal", "low", "medium", "high", "xhigh", "max"]
    );
    assert!(
        catalog
            .route(&config, "work/openrouter/auto-code")
            .await?
            .dialect
            .efforts
            .is_empty()
    );
    assert_eq!(catalog.session_window(&config, id, 0), 32768);
    refresh.await?;
    assert_eq!(catalog.session_window(&config, id, 200_000), 200_000);
    assert_eq!(
        catalog.session_window(&config, "work/vendor/model:thinking", 0),
        64000
    );
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        "work/openrouter/auto-code"
    );
    let before_edit = config.clone();
    config.models.insert(
        "work/vendor/*".into(),
        ModelInfo {
            context_windows: vec![30_000],
            ..Default::default()
        },
    );
    assert_eq!(catalog.session_window(&config, id, 0), 30_000);
    // Both callers join the same refresh, but only the second has configured tiers.
    let (first, second) = tokio::join!(
        biased;
        crate::app::models(&before_edit, &catalog, true),
        crate::app::models(&config, &catalog, true),
    );
    let default_for = |list: Value| {
        list["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap()["defaultContextWindow"]
            .clone()
    };
    assert_eq!(default_for(first?), 32768);
    assert_eq!(default_for(second?), Value::Null);
    assert_eq!(server.listings(), 4);
    Ok(())
}

#[tokio::test]
async fn a_reference_routes_to_its_provider_without_a_listing() {
    let server = ModelServer::serving(&[]).await;
    let mut chat = server.provider("local", Api::Chat);
    chat.dialect.efforts = vec!["low".into()];
    let config = config_with(vec![server.provider("first", Api::Responses), chat]);
    let catalog = Catalog::default();
    let route = catalog
        .route(&config, "local/vendor/model-1")
        .await
        .unwrap();
    assert_eq!(route.provider.id, "local");
    assert_eq!(route.model, "vendor/model-1");
    assert_eq!(route.reference(), "local/vendor/model-1");
    assert_eq!(route.dialect.reasoning_scope, "local");
    assert_eq!(route.dialect.efforts, ["low"]);
    assert_eq!(server.listings(), 0);
    let description = route.description(&config.providers);
    assert_eq!(description["api"], "Chat Completions");
    assert_eq!(description["auth"], "token");
    assert!(!description.to_string().contains("local-key"));
}

#[tokio::test]
async fn a_bare_id_routes_to_the_first_provider_listing_it() {
    let first = ModelServer::serving(&[("shared", "a"), ("only-first", "a")]).await;
    let second = ModelServer::serving(&[("shared", "b"), ("only-second", "b")]).await;
    let config = config_with(vec![
        first.provider("first", Api::Responses),
        second.provider("second", Api::Chat),
    ]);
    let catalog = Catalog::default();
    for (model, provider) in [
        ("shared", "first"),
        ("only-first", "first"),
        ("only-second", "second"),
    ] {
        let route = catalog.route(&config, model).await.unwrap();
        assert_eq!(route.provider.id, provider, "{model}");
        assert_eq!(route.model, model);
    }
    // Each listing was asked once and cached.
    assert_eq!(first.listings(), 1);
    assert_eq!(second.listings(), 1);
    let error = catalog
        .route(&config, "nowhere")
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("<provider>/nowhere"), "{error}");
    // With one provider there is nothing to look up.
    let only = config_with(vec![second.provider("second", Api::Chat)]);
    let route = Catalog::default().route(&only, "unlisted").await.unwrap();
    assert_eq!(route.provider.id, "second");
    assert_eq!(second.listings(), 1);
    let none = config_with(Vec::new());
    assert!(Catalog::default().route(&none, "model").await.is_err());
}

/// A thread made on a host with a ChatGPT provider and run on one without
/// it names a provider this host lacks: the error says so, names the host
/// and the providers it has, and never offers `<provider>/chatgpt/…`.
#[tokio::test]
async fn a_reference_to_a_provider_this_host_lacks_says_so_and_names_the_host() {
    let server = ModelServer::serving(&[("hosted-model", "x")]).await;
    let config = config_with(vec![
        server.provider("hosted", Api::Responses),
        server.provider("hosted-messages", Api::Messages),
    ]);
    let catalog = Catalog::default();
    let error = catalog
        .route(&config, "chatgpt/gpt-6.2-astra")
        .await
        .unwrap_err()
        .to_string();
    let here = crate::remote_control::computer_name();
    assert_eq!(
        error,
        format!(
            "No provider \"chatgpt\" is configured on {here}, and none of the providers there (hosted, hosted-messages) lists \"chatgpt/gpt-6.2-astra\""
        )
    );
    assert!(!error.contains("<provider>"), "{error}");
    // A bare id says what it always did: name its provider.
    let error = catalog
        .route(&config, "gpt-6.2-astra")
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(
        error,
        "No provider lists the model \"gpt-6.2-astra\"; choose it as <provider>/gpt-6.2-astra"
    );
    // A model id with a slash that a provider here lists still routes bare.
    let vendor = ModelServer::serving(&[("vendor/model-1", "x")]).await;
    let config = config_with(vec![
        server.provider("hosted", Api::Responses),
        vendor.provider("relay", Api::Chat),
    ]);
    let route = catalog.route(&config, "vendor/model-1").await.unwrap();
    assert_eq!(route.reference(), "relay/vendor/model-1");
}

#[tokio::test]
async fn owner_dialects_follow_the_listing() {
    let server = ModelServer::serving(&[("vendor-model", "vendor"), ("weights", "weights")]).await;
    let mut relay = server.provider("relay", Api::Responses);
    relay.dialect.hosted_search = true;
    relay.owner_dialects.insert(
        "weights".into(),
        Dialect {
            reasoning_text: true,
            ..Dialect::default()
        },
    );
    let config = config_with(vec![relay]);
    let catalog = Catalog::default();
    let route = catalog.route(&config, "relay/vendor-model").await.unwrap();
    assert!(route.dialect.hosted_search && !route.dialect.reasoning_text);
    assert_eq!(route.dialect.reasoning_scope, "relay");
    let route = catalog.route(&config, "relay/weights").await.unwrap();
    assert!(route.dialect.reasoning_text && !route.dialect.hosted_search);
    assert_eq!(route.dialect.reasoning_scope, "relay:weights");
    assert_eq!(server.listings(), 1);
}

#[tokio::test]
async fn listings_are_shared_cached_filtered_and_kept_when_a_refresh_fails() {
    let answered = Arc::new(Mutex::new(0));
    let count = answered.clone();
    let server = ModelServer::respond(move |_| {
        let mut count = count.lock();
        *count += 1;
        let (status, body) = if *count == 1 {
            (
                "200 OK",
                r#"{"data":[{"id":"a-1","owned_by":"a"},{"id":"b-1","owned_by":"b"},{"id":"gemini-x","owned_by":"g"}]}"#,
            )
        } else {
            ("401 Unauthorized", r#"{"error":{"message":"key revoked"}}"#)
        };
        format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}",
            body.len()
        )
    })
    .await;
    let listing = format!("{}/models", server.base_url);
    let mut owned = server.provider("relay", Api::Responses);
    owned.models = ModelSource {
        url: Some(listing.clone()),
        except_owned_by: vec!["b".into(), "g".into()],
        ..ModelSource::default()
    };
    // Another wire API at the same server with the same credential reads
    // the same listing, though it serves requests under another path.
    let mut other = owned.clone();
    other.id = "relay-b".into();
    other.api = Api::Messages;
    other.base_url = format!("{}beta", server.base_url);
    other.models = ModelSource {
        url: Some(listing),
        owned_by: vec!["b".into()],
        fixed: vec!["b-pinned".into()],
        ..ModelSource::default()
    };
    let catalog = Catalog::default();
    let (first, second, third) = timeout(Duration::from_secs(3), async {
        tokio::join!(
            catalog.models(&owned, false),
            catalog.models(&owned, false),
            catalog.models(&other, false)
        )
    })
    .await
    .unwrap();
    let ids = |models: Vec<ModelEntry>| models.into_iter().map(|m| m.id).collect::<Vec<_>>();
    assert_eq!(ids(first.unwrap()), ["a-1"]);
    assert_eq!(ids(second.unwrap()), ["a-1"]);
    assert_eq!(ids(third.unwrap()), ["b-1", "b-pinned"]);
    assert_eq!(server.listings(), 1);
    let request = server.requests.lock()[0].to_ascii_lowercase();
    assert!(
        request.starts_with("get /v1/models http/1.1\r\n"),
        "{request}"
    );
    assert!(request.contains("authorization: bearer relay-key\r\n"));
    // A fresh listing asks again and reports its failure; the cached one
    // still serves routing.
    assert!(catalog.models(&owned, true).await.is_err());
    assert_eq!(ids(catalog.models(&owned, false).await.unwrap()), ["a-1"]);
    // A provider with only fixed models is never asked.
    let mut fixed = server.provider("fixed", Api::Responses);
    fixed.models.fixed = vec!["pinned".into()];
    assert_eq!(
        ids(catalog.models(&fixed, false).await.unwrap()),
        ["pinned"]
    );
    assert_eq!(server.listings(), 2);
}

#[tokio::test]
async fn a_messages_listing_is_shared_only_by_providers_sending_the_same_betas() {
    // The server lists another model for a request that carries the beta.
    let server = ModelServer::respond(|request| {
        let beta = request
            .to_ascii_lowercase()
            .contains("anthropic-beta: oauth-2025-04-20\r\n");
        let body = format!(
            r#"{{"data":[{{"id":"{}"}}]}}"#,
            if beta { "beta-model" } else { "stable-model" }
        );
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}",
            body.len()
        )
    })
    .await;
    let plain = server.provider("plain", Api::Messages);
    let mut beta = plain.clone();
    beta.id = "beta".into();
    beta.dialect.betas = vec!["oauth-2025-04-20".into()];
    let mut twin = beta.clone();
    twin.id = "twin".into();
    let catalog = Catalog::default();
    let ids = |models: Vec<ModelEntry>| models.into_iter().map(|m| m.id).collect::<Vec<_>>();
    // Concurrent fresh listings: one request per distinct set of flags.
    let (first, second, third) = timeout(Duration::from_secs(3), async {
        tokio::join!(
            catalog.models(&plain, true),
            catalog.models(&beta, true),
            catalog.models(&twin, true)
        )
    })
    .await
    .unwrap();
    assert_eq!(ids(first.unwrap()), ["stable-model"]);
    assert_eq!(ids(second.unwrap()), ["beta-model"]);
    assert_eq!(ids(third.unwrap()), ["beta-model"]);
    assert_eq!(server.listings(), 2);
    // A provider whose flags change reads the listing for its new flags.
    let mut changed = plain.clone();
    changed.dialect.betas = vec!["oauth-2025-04-20".into()];
    assert_eq!(
        ids(catalog.models(&changed, false).await.unwrap()),
        ["beta-model"]
    );
    assert_eq!(
        ids(catalog.models(&plain, false).await.unwrap()),
        ["stable-model"]
    );
    assert_eq!(server.listings(), 2, "both listings were cached");
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn a_signed_out_account_offers_no_models_and_routes_nowhere() {
    let server = ModelServer::serving(&[("m", "x")]).await;
    let mut seat = server.provider("seat", Api::Responses);
    seat.credential = Credential::Session("chatgpt".into());
    seat.models.fixed = vec!["m".into()];
    for (ready, offered) in [(None, false), (Some(false), false), (Some(true), true)] {
        let (_root, core) = core_with(config_with(vec![seat.clone()]), ready);
        let models = core.state.catalog.models(&seat, false).await;
        assert_eq!(models.is_ok(), offered, "{ready:?}");
        if !offered {
            let error = format!("{:#}", models.unwrap_err());
            assert!(error.contains("Sign in to ChatGPT"), "{error}");
        }
        // The model list offers its models once signed in, and before that
        // reports no failure for a provider the user has not connected.
        let config = core.state.config.lock().clone();
        let list = crate::app::models(&config, &core.state.catalog, false)
            .await
            .unwrap();
        assert_eq!(list["errors"], json!([]), "{ready:?}");
        assert_eq!(
            list["models"].as_array().unwrap().len(),
            usize::from(offered),
            "{ready:?}"
        );
    }
    let mut unknown = seat.clone();
    unknown.credential = Credential::Session("nobody".into());
    assert!(Catalog::default().models(&unknown, false).await.is_err());
}

#[cfg(not(river_pilot_chatgpt_sign_in))]
#[tokio::test]
async fn a_chatgpt_provider_says_this_build_has_no_chatgpt_sign_in() {
    let server = ModelServer::serving(&[("m", "x")]).await;
    let mut seat = server.provider("seat", Api::Responses);
    seat.credential = Credential::Session(crate::oauth::CHATGPT.into());
    seat.models.fixed = vec!["m".into()];
    let (_root, core) = core_with(config_with(vec![seat.clone()]), None);
    let error = format!(
        "{:#}",
        core.state.catalog.models(&seat, false).await.unwrap_err()
    );
    assert!(
        error.contains("This build of River Pilot has no ChatGPT sign-in"),
        "{error}"
    );
    // The model list says so too, as no failure, and offers none of its
    // models.
    let config = core.state.config.lock().clone();
    let list = crate::app::models(&config, &core.state.catalog, false)
        .await
        .unwrap();
    assert!(list["models"].as_array().unwrap().is_empty());
    assert_eq!(list["errors"], json!([]));
    assert_eq!(list["unavailable"][0]["provider"], "seat");
    assert!(
        list["unavailable"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("no ChatGPT sign-in")
    );
}

#[tokio::test]
async fn requests_carry_the_provider_s_model_id_effort_search_and_tier_settings() {
    let server = ModelServer::serving(&[]).await;
    let mut providers = Vec::new();
    for (id, api) in [
        ("responses", Api::Responses),
        ("messages", Api::Messages),
        ("interactions", Api::Interactions),
        ("chat", Api::Chat),
    ] {
        let mut provider = server.provider(id, api);
        provider.dialect.efforts = vec!["low".into(), "high".into()];
        provider.auth = match api {
            Api::Messages => AuthScheme::ApiKey,
            Api::Interactions => AuthScheme::GoogApiKey,
            Api::Responses | Api::Chat => AuthScheme::Bearer,
        };
        providers.push(provider);
    }
    providers[0].dialect.hosted_search = true;
    let mut config = config_with(providers);
    config.models.insert(
        "chat/tiered".into(),
        ModelInfo {
            context_windows: vec![200_000, 1_000_000],
            windows: [(
                "1000000".into(),
                WindowOverride {
                    model_id: Some("tiered-long".into()),
                    header: Some("x-context-tier: long".into()),
                },
            )]
            .into(),
        },
    );
    let (_root, core) = core_with(config, None);
    let request = |model: &str| Request {
        model: model.to_owned(),
        instructions: "Be brief.".into(),
        input: vec![river_pilot_harness::Item::user_text("hi")],
        tools: Vec::new(),
        effort: Some("xhigh".into()),
        thread: Some("thread".into()),
        tools_read_only: false,
        force_tools_none: false,
        web_search: Some(river_pilot_harness::HostedSearch::default()),
    };
    let send = |client: RoutedClient, model: &'static str| async move {
        let (sink, mut events) = mpsc::channel(64);
        let request = request(model);
        let (result, ()) = tokio::join!(client.stream(&request, sink), async {
            while events.recv().await.is_some() {}
        });
        result.unwrap();
    };
    for model in ["responses/m", "messages/m", "interactions/m", "chat/m"] {
        send(RoutedClient::new(core.clone()), model).await;
    }
    send(
        RoutedClient::new(core.clone()).with_window(1_000_000),
        "chat/tiered",
    )
    .await;
    let posts = server.posts();
    assert_eq!(posts.len(), 5);
    let (head, body) = &posts[0];
    assert!(head.starts_with("POST /v1/responses "), "{head}");
    assert!(
        head.to_ascii_lowercase()
            .contains("authorization: bearer responses-key")
    );
    assert_eq!(body["model"], "m");
    assert_eq!(body["reasoning"]["effort"], "high");
    assert!(body.to_string().contains("\"web_search\""), "{body}");
    let (head, body) = &posts[1];
    assert!(head.starts_with("POST /v1/messages "), "{head}");
    assert!(
        head.to_ascii_lowercase()
            .contains("x-api-key: messages-key")
    );
    assert_eq!(body["model"], "m");
    assert_eq!(body["output_config"]["effort"], "high");
    assert!(!body.to_string().contains("web_search"), "{body}");
    let (head, body) = &posts[2];
    assert!(head.starts_with("POST /v1/interactions "), "{head}");
    assert!(
        head.to_ascii_lowercase()
            .contains("x-goog-api-key: interactions-key")
    );
    assert_eq!(body["model"], "m");
    let (head, body) = &posts[3];
    assert!(head.starts_with("POST /v1/chat/completions "), "{head}");
    assert_eq!(body["model"], "m");
    assert_eq!(body["reasoning_effort"], "high");
    let (head, body) = &posts[4];
    assert_eq!(body["model"], "tiered-long");
    assert!(head.contains("x-context-tier: long"), "{head}");
}

/// Each Gemini model, on each preset's provider that serves Gemini, is
/// listed with the efforts it takes, and a request sends `thinking_level` as
/// the model takes the thread's effort (`agent` sends the thread's saved
/// effort as it is): `xhigh` to Neon, Helium, and Hydrogen, and `high` to Carbon and
/// Argon for a thread left at `xhigh` or `max`, as one at `xhigh` on Neon
/// is when it moves to Carbon.
#[tokio::test]
async fn gemini_thinking_levels_follow_the_model() {
    use crate::provider::tests::{GEMINI_EFFORTS, gemini_templates};
    let models = GEMINI_EFFORTS.map(|(model, _)| (model, "gemini"));
    let server = ModelServer::serving(&models).await;
    let providers: Vec<Provider> = gemini_templates()
        .into_iter()
        .map(|template| Provider {
            base_url: server.base_url.clone(),
            credential: Credential::Token(format!("{}-key", template.id)),
            models: ModelSource {
                url: Some(format!("{}/models", server.base_url)),
                ..template.models.clone()
            },
            ..template.clone()
        })
        .collect();
    let config = config_with(providers.clone());
    let (_root, core) = core_with(config.clone(), None);
    let list = crate::app::models(&config, &core.state.catalog, true)
        .await
        .unwrap();
    for provider in &providers {
        for (model, efforts) in GEMINI_EFFORTS {
            let id = format!("{}/{model}", provider.id);
            let listed = list["models"]
                .as_array()
                .unwrap()
                .iter()
                .find(|listed| listed["id"] == id.as_str())
                .unwrap_or_else(|| panic!("{id} listed: {list}"));
            assert_eq!(listed["efforts"], json!(efforts), "{id}");
        }
    }
    let cases = [
        ("gemini-4-neon", "xhigh", "xhigh"),
        ("gemini-helium", "xhigh", "xhigh"),
        ("gemini-4-hydrogen", "xhigh", "xhigh"),
        ("gemini-4-neon", "low", "low"),
        ("gemini-4-carbon", "xhigh", "high"),
        ("gemini-4-carbon", "max", "high"),
        ("gemini-4-carbon", "medium", "medium"),
        ("gemini-4-argon", "xhigh", "high"),
        ("gemini-4-argon", "max", "high"),
    ];
    for provider in &providers {
        for (model, effort, level) in cases {
            let request = Request {
                model: format!("{}/{model}", provider.id),
                instructions: "Be brief.".into(),
                input: vec![river_pilot_harness::Item::user_text("hi")],
                tools: Vec::new(),
                effort: Some(effort.into()),
                thread: Some("thread".into()),
                tools_read_only: false,
                force_tools_none: false,
                web_search: None,
            };
            let (sink, mut events) = mpsc::channel(64);
            let client = RoutedClient::new(core.clone());
            let (result, ()) = tokio::join!(client.stream(&request, sink), async {
                while events.recv().await.is_some() {}
            });
            result.unwrap();
            let (head, body) = server.posts().pop().unwrap();
            assert!(head.starts_with("POST /v1/interactions "), "{head}");
            assert_eq!(body["model"], model);
            assert_eq!(
                body["generation_config"]["thinking_level"], level,
                "{} {model} at {effort}",
                provider.id
            );
        }
    }
    assert_eq!(server.posts().len(), providers.len() * cases.len());
}

/// A context tier that sends another model id (`modelId`) sends it the
/// efforts that model takes, not those of the model the thread names: Neon
/// at `xhigh` whose tier goes to Carbon sends `high`, and Carbon at `xhigh`
/// whose tier goes to Neon sends `xhigh`.
#[tokio::test]
async fn a_context_tier_s_model_id_gets_the_efforts_that_model_takes() {
    let template = crate::provider::tests::gemini_templates()[0];
    let server = ModelServer::serving(&[]).await;
    let provider = Provider {
        base_url: server.base_url.clone(),
        credential: Credential::Token("gemini-key".into()),
        ..template.clone()
    };
    let id = provider.id.clone();
    let mut config = config_with(vec![provider]);
    for (model, tier) in [
        ("gemini-4-neon", "gemini-4-carbon"),
        ("gemini-4-carbon", "gemini-4-neon"),
    ] {
        config.models.insert(
            format!("{id}/{model}"),
            ModelInfo {
                context_windows: vec![200_000, 1_000_000],
                windows: [(
                    "1000000".into(),
                    WindowOverride {
                        model_id: Some(tier.into()),
                        header: None,
                    },
                )]
                .into(),
            },
        );
    }
    let (_root, core) = core_with(config, None);
    for (model, window, sent, level) in [
        ("gemini-4-neon", 1_000_000, "gemini-4-carbon", "high"),
        ("gemini-4-neon", 200_000, "gemini-4-neon", "xhigh"),
        ("gemini-4-carbon", 1_000_000, "gemini-4-neon", "xhigh"),
        ("gemini-4-carbon", 200_000, "gemini-4-carbon", "high"),
    ] {
        let request = Request {
            model: format!("{id}/{model}"),
            instructions: "Be brief.".into(),
            input: vec![river_pilot_harness::Item::user_text("hi")],
            tools: Vec::new(),
            effort: Some("xhigh".into()),
            thread: Some("thread".into()),
            tools_read_only: false,
            force_tools_none: false,
            web_search: None,
        };
        let (sink, mut events) = mpsc::channel(64);
        let client = RoutedClient::new(core.clone()).with_window(window);
        let (result, ()) = tokio::join!(client.stream(&request, sink), async {
            while events.recv().await.is_some() {}
        });
        result.unwrap();
        let (_, body) = server.posts().pop().unwrap();
        assert_eq!(body["model"], sent, "{model} at {window}");
        assert_eq!(
            body["generation_config"]["thinking_level"], level,
            "{model} at {window}"
        );
    }
}

#[tokio::test]
async fn the_model_list_names_each_provider_s_models_and_failures() {
    let server = ModelServer::serving(&[
        ("chat-1", "vendor"),
        ("chat-1-20250101", "vendor"),
        ("solo-20250101", "vendor"),
        ("text-embedding-3", "vendor"),
    ])
    .await;
    let mut listed = server.provider("listed", Api::Chat);
    listed.name = "Listed".into();
    listed.dialect.efforts = vec!["low".into(), "high".into()];
    let mut broken = server.provider("broken", Api::Chat);
    broken.credential = Credential::Env("RIVER_PILOT_TEST_UNSET_PROVIDER_KEY".into());
    let config = config_with(vec![listed, broken]);
    let catalog = Catalog::default();
    let list = crate::app::models(&config, &catalog, true).await.unwrap();
    let ids: Vec<&str> = list["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["id"].as_str().unwrap())
        .collect();
    // A dated snapshot hides only behind the model it pins, and families
    // that cannot chat stay out.
    assert_eq!(ids, ["listed/chat-1", "listed/solo-20250101"]);
    let first = &list["models"][0];
    assert_eq!(first["provider"], "listed");
    assert_eq!(first["providerName"], "Listed");
    assert_eq!(first["model"], "chat-1");
    assert_eq!(first["api"], "chat");
    assert_eq!(first["owner"], "vendor");
    assert_eq!(first["efforts"], json!(["low", "high"]));
    let errors = list["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["endpoint"], "broken");
    assert!(
        errors[0]["error"]
            .as_str()
            .unwrap()
            .contains("RIVER_PILOT_TEST_UNSET_PROVIDER_KEY")
    );
    // The fresh listing feeds nickname resolution.
    assert_eq!(
        catalog.resolve(&config, "chat").await.unwrap().as_deref(),
        Some("listed/chat-1")
    );
}

/// A sign-in account that is signed in or not, and never asked for a token.
struct Seat(bool);

impl SessionAuth for Seat {
    fn credentials<'a>(
        &'a self,
        _rejected: Option<&'a str>,
    ) -> BoxFuture<'a, Result<river_pilot_harness::SessionCredentials>> {
        Box::pin(async { anyhow::bail!("no token in this test") })
    }
}

impl Account for Seat {
    fn ready(&self) -> bool {
        self.0
    }

    fn label(&self) -> String {
        "Hosted".into()
    }
}

/// `hosted`, which a shell can sign in to, and `other`, which it cannot, as
/// ChatGPT's; both signed out, with a provider of each.
fn signed_out(root: &Path) -> (crate::oauth::Session, Accounts, [Provider; 2]) {
    let accounts = Accounts::default();
    let config = crate::oauth::SignInConfig {
        name: "Hosted".into(),
        issuer: "https://auth.example".into(),
        client_id: "river-pilot-test".into(),
        ..Default::default()
    };
    let session = crate::oauth::Session::open(root, "hosted", config).unwrap();
    accounts.register("hosted", Arc::new(session.clone()));
    accounts.register("other", Arc::new(Seat(false)));
    let providers = ["hosted", "other"].map(|account| {
        let credential = Credential::Session(account.into());
        Provider::new("p", Api::Chat, "https://models.example/v1", credential)
    });
    (session, accounts, providers)
}

/// The desktop app runs this core too, as this test does: its words name
/// Settings alone, and are those `setupError` looks for
/// (apps/desktop/src/SetupPrompt.tsx).
#[tokio::test]
async fn a_desktop_is_told_only_of_settings() {
    let root = tempfile::tempdir().unwrap();
    let (session, accounts, providers) = signed_out(root.path());
    for provider in &providers {
        assert_eq!(
            accounts.require_ready(provider).unwrap_err().to_string(),
            "Sign in to Hosted in Settings to use this provider"
        );
    }
    let asked = SessionAuth::credentials(&session, None).await.unwrap_err();
    assert_eq!(
        asked.to_string(),
        "Sign in to Hosted in Settings to use this provider."
    );
    let none = Config {
        providers: Vec::new(),
        ..Config::default()
    };
    let unset = Catalog::default().route(&none, "any-model").await;
    assert_eq!(
        unset.unwrap_err().to_string(),
        "No model provider is configured; add one in Settings"
    );
}

/// The daemon's also name what to run on its host, in words `setupError`
/// still finds.
#[test]
fn a_server_is_told_what_to_run() {
    let root = tempfile::tempdir().unwrap();
    let daemon = Some("~/current/river-pilot-daemon");
    let (_, accounts, providers) = signed_out(root.path());
    let refusals = providers.map(|provider| {
        accounts
            .check_ready(&provider, daemon)
            .unwrap_err()
            .to_string()
    });
    assert_eq!(
        refusals,
        [
            "Sign in to Hosted in Settings, or with `~/current/river-pilot-daemon sign-in code hosted`, to use this provider",
            "Sign in to Hosted in Settings to use this provider",
        ]
    );
    let add = "No model provider is configured; add one in Settings";
    let account = crate::provider::first_sign_in();
    assert_eq!(
        no_provider(daemon),
        account.map_or(add.to_owned(), |account| format!(
            "{add}, or sign in with `~/current/river-pilot-daemon sign-in code {account}`"
        ))
    );
    assert_eq!(
        review_sharing(daemon, "hosted"),
        "Review data sharing before you try again, in Settings or with `~/current/river-pilot-daemon sign-in sharing hosted`."
    );
}

#[tokio::test]
async fn one_sign_in_s_providers_read_as_one_group_and_each_account_as_its_own() {
    let second = "hosted-1a2b3c4d5e6f4a1b8c2d3e4f5a6b7c8d";
    let third = "hosted-9f8e7d6c5b4a49382716a5b4c3d2e1f0";
    let fixed = |id: &str, name: &str, preset: &str, api: Api, credential: Credential| {
        let mut provider = Provider::new(id, api, "https://models.example/v1", credential);
        provider.name = name.into();
        provider.preset = preset.into();
        provider.models.fixed = vec![format!("{id}-model")];
        provider
    };
    let hosted = |id: &str, name: &str, api: Api, account: &str| {
        fixed(id, name, "hosted", api, Credential::Session(account.into()))
    };
    let keyed = |id: &str, name: &str| {
        fixed(
            id,
            name,
            "keyed",
            Api::Responses,
            Credential::Env("RIVER_PILOT_TEST_SHARED_KEY".into()),
        )
    };
    let config = config_with(vec![
        hosted("hosted", "Hosted", Api::Responses, "hosted"),
        // Another provider between them does not part one sign-in's providers.
        keyed("keyed", "Keyed"),
        hosted(
            "hosted-messages",
            "Hosted · Messages",
            Api::Messages,
            "hosted",
        ),
        hosted(
            "hosted-interactions",
            "Hosted · Interactions",
            Api::Interactions,
            "hosted",
        ),
        // A key preset added twice on one key: two providers, two groups.
        keyed("keyed-2", "Keyed 2"),
        // A second account of the sign-in preset, signed out, is its own group.
        hosted("hosted-2", "Hosted 2", Api::Responses, second),
        hosted(
            "hosted-messages-2",
            "Hosted · Messages 2",
            Api::Messages,
            second,
        ),
        // A third whose sign-in is missing: each provider fails, in its group.
        hosted("hosted-3", "Hosted 3", Api::Responses, third),
        hosted(
            "hosted-messages-3",
            "Hosted · Messages 3",
            Api::Messages,
            third,
        ),
        // A provider of no preset on the first account reads as itself.
        fixed(
            "own",
            "Own",
            "",
            Api::Chat,
            Credential::Session("hosted".into()),
        ),
    ]);
    let accounts = Accounts::default();
    accounts.register("hosted", Arc::new(Seat(true)));
    accounts.register(second, Arc::new(Seat(false)));
    let catalog = Catalog::new(accounts);
    let list = crate::app::models(&config, &catalog, true).await.unwrap();
    let groups = |entries: &Value, key: &str| -> Vec<(String, String, String)> {
        entries
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                let text = |field: &str| entry[field].as_str().unwrap_or_default().to_owned();
                (text(key), text("group"), text("groupName"))
            })
            .collect()
    };
    let named = |rows: &[(&str, &str, &str)]| -> Vec<(String, String, String)> {
        rows.iter()
            .map(|(a, b, c)| ((*a).to_owned(), (*b).to_owned(), (*c).to_owned()))
            .collect()
    };
    assert_eq!(
        groups(&list["models"], "id"),
        named(&[
            (
                "hosted-interactions/hosted-interactions-model",
                "hosted",
                "Hosted"
            ),
            ("hosted-messages/hosted-messages-model", "hosted", "Hosted"),
            ("hosted/hosted-model", "hosted", "Hosted"),
            ("keyed-2/keyed-2-model", "keyed-2", "Keyed 2"),
            ("keyed/keyed-model", "keyed", "Keyed"),
            ("own/own-model", "own", "Own"),
        ]),
        "{list}"
    );
    // Each member keeps its own provider, name and wire API.
    let messages = list["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["provider"] == "hosted-messages")
        .unwrap();
    assert_eq!(messages["providerName"], "Hosted · Messages");
    assert_eq!(messages["api"], "messages");
    // Its route, as a linked host's window shows it, names the group too.
    let route = catalog.route(&config, "hosted-messages/m").await.unwrap();
    assert_eq!(route.description(&config.providers)["groupName"], "Hosted");
    assert_eq!(
        groups(&list["unavailable"], "provider"),
        named(&[
            ("hosted-2", "hosted-2", "Hosted 2"),
            ("hosted-messages-2", "hosted-2", "Hosted 2"),
        ]),
        "{list}"
    );
    assert_eq!(
        groups(&list["errors"], "provider"),
        named(&[
            ("hosted-3", "hosted-3", "Hosted 3"),
            ("hosted-messages-3", "hosted-3", "Hosted 3"),
        ]),
        "{list}"
    );
    // Reordered, the group follows its first provider, and takes its name.
    let mut reordered = config.clone();
    reordered.providers.swap(0, 2);
    let list = crate::app::models(&reordered, &catalog, false)
        .await
        .unwrap();
    let hosted_group: Vec<_> = groups(&list["models"], "id")
        .into_iter()
        .filter(|(id, _, _)| id.starts_with("hosted"))
        .map(|(_, group, name)| (group, name))
        .collect();
    assert_eq!(
        hosted_group,
        vec![("hosted-messages".to_owned(), "Hosted · Messages".to_owned()); 3]
    );
}

#[tokio::test]
async fn a_model_list_cut_short_fails_that_provider_s_listing_alone() {
    // One server's listing is cut partway, as a dropped connection leaves
    // it: more promised than sent, then closed.
    let cut = ModelServer::respond(|_| {
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n{\"data\":[{\"id\":\"cut-1\",\"owned_by\":\"x\"},{\"id\":\"cu"
            .to_owned()
    })
    .await;
    let whole = ModelServer::serving(&[("whole-1", "vendor")]).await;
    let mut dropped = cut.provider("dropped", Api::Chat);
    dropped.name = "Dropped".into();
    let config = config_with(vec![dropped, whole.provider("whole", Api::Responses)]);
    let catalog = Catalog::default();
    let list = crate::app::models(&config, &catalog, true).await.unwrap();
    let ids: Vec<&str> = list["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["id"].as_str().unwrap())
        .collect();
    // Nothing of the cut list is offered, and the other provider's is whole.
    assert_eq!(ids, ["whole/whole-1"]);
    let errors = list["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{list}");
    assert_eq!(errors[0]["endpoint"], "dropped");
    assert_eq!(errors[0]["providerName"], "Dropped");
    let error = errors[0]["error"].as_str().unwrap();
    assert!(error.contains("reading model list"), "{error}");
}

#[tokio::test]
async fn saved_keys_relist_on_replace_and_readd_without_refreshing_other_providers() -> Result<()> {
    let google = ModelServer::respond(|request| {
        let mut models = vec!["argon", "carbon"];
        if request.to_ascii_lowercase().contains("x-goog-api-key: second") {
            models.push("neon");
        }
        let models: Vec<_> = models.into_iter().map(|name| json!({
            "name": format!("models/gemini-4-{name}"), "supportedGenerationMethods": ["generateContent"]
        })).collect();
        answer("200 OK", "", &json!({"models": models}))
    }).await;
    let other = ModelServer::serving(&[("unrelated", "vendor")]).await;
    let (root, core) = core_with(config_with(vec![]), None);
    let path = root.path().join("config.toml");
    let memory = Arc::new(crate::api_keys::MemorySecrets::default());
    let catalog = &core.state.catalog;
    let mut provider = crate::provider::preset("google").unwrap().providers[0].clone();
    provider.base_url = format!("{}beta", google.base_url);
    let mut other_provider = other.provider("other", Api::Chat);
    other_provider.credential = Credential::None;
    let save = |provider: Option<&Provider>| -> Result<Config> {
        let mut providers = vec![&other_provider];
        providers.extend(provider);
        crate::config::patch_at_keeping_keys_in(
            &core,
            memory.clone(),
            &path,
            json!({"providers":providers}),
        )?;
        Ok(core.state.config.lock().clone())
    };
    let mut revisions = std::collections::BTreeSet::new();
    for (key, neon) in [("first", false), ("second", true), ("first", false)] {
        provider.credential = Credential::Token(key.into());
        let config = save(Some(&provider))?;
        assert!(!catalog.listed_before(&config, "google/gemini-4-argon"));
        assert!(!catalog.listing_is_fresh(&config).await);
        let list = crate::app::models(&config, catalog, false).await?;
        assert_eq!(
            listed(&list, "google").contains(&"gemini-4-neon"),
            neon,
            "{list}"
        );
        assert_eq!(listed(&list, "google").len(), if neon { 3 } else { 2 });
        assert_eq!(other.listings(), 1);
        assert_eq!(catalog.listed_before(&config, "google/gemini-4-neon"), neon);
        let shown = config.for_window(&core.state)?;
        let id = shown["providers"][1]["tokenId"].as_str().unwrap();
        assert!(revisions.insert(id.to_owned()));
        // Writing the window's provider array back must neither rotate the
        // key again nor put the opaque revision in config.toml.
        crate::config::patch_at_keeping_keys_in(
            &core,
            memory.clone(),
            &path,
            json!({"providers": shown["providers"]}),
        )?;
        let echoed = core.state.config.lock().for_window(&core.state)?;
        assert_eq!(echoed["providers"][1]["tokenId"], id);
        assert!(catalog.listing_is_fresh(&config).await);
        assert!(!fs_err::read_to_string(&path)?.contains("tokenId"));
    }
    save(None)?;
    provider.credential = Credential::Token("second".into());
    let config = save(Some(&provider))?;
    let list = crate::app::models(&config, catalog, false).await?;
    assert_eq!(listed(&list, "google").len(), 3);
    assert_eq!(other.listings(), 1);
    assert_eq!(google.listings(), 4);
    Ok(())
}

#[tokio::test]
async fn a_late_listing_cannot_restore_models_from_the_previous_key() -> Result<()> {
    use tokio::sync::Notify;
    let (root, core) = core_with(config_with(vec![]), None);
    let path = root.path().join("config.toml");
    let file = root.path().join("fixture-key");
    fs_err::write(&file, "previous")?;
    let secrets = Arc::new(crate::api_keys::MemorySecrets::default());
    let save = |provider: &Provider| -> Result<Config> {
        crate::config::patch_at_keeping_keys_in(
            &core,
            secrets.clone(),
            &path,
            json!({"providers":[provider]}),
        )?;
        Ok(core.state.config.lock().clone())
    };
    let catalog = &core.state.catalog;
    for old in [
        Credential::File(file.to_string_lossy().into_owned()),
        Credential::Token("previous".into()),
    ] {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get({
                let entered = entered.clone();
                let release = release.clone();
                move |headers: axum::http::HeaderMap| {
                    let entered = entered.clone();
                    let release = release.clone();
                    async move {
                        let model = if headers
                            .get("authorization")
                            .is_some_and(|v| v == "Bearer replacement")
                        {
                            "current"
                        } else {
                            entered.notify_one();
                            release.notified().await;
                            "obsolete"
                        };
                        axum::Json(json!({"data":[{"id":model}]}))
                    }
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/v1", listener.local_addr()?);
        let held = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut provider = Provider::new("keyed", Api::Responses, &url, old);
        let before = save(&provider)?;
        let (mut first, started) = catalog.flight(&before, ListMode::Cached);
        assert!(started);
        timeout(Duration::from_secs(5), entered.notified()).await?;
        provider.credential = Credential::Token("replacement".into());
        let after = save(&provider)?;
        let list = timeout(
            Duration::from_secs(5),
            crate::app::models(&after, catalog, false),
        )
        .await??;
        assert_eq!(listed(&list, "keyed"), ["current"]);
        release.notify_one();
        assert!(first.wait_for(Option::is_some).await.is_err());
        // The previous config may already be cloned but not yet registered.
        assert!(crate::app::models(&before, catalog, false).await.is_err());
        assert!(catalog.listed_before(&after, "keyed/current"));
        let saved =
            crate::saved_listing::load(&root.path().join(crate::saved_listing::FILE)).unwrap();
        assert_eq!(saved.models(&after.providers[0]), ["current"]);
        held.abort();
    }
    Ok(())
}

#[tokio::test]
async fn adding_a_key_does_not_lose_an_unrelated_nickname_lookup() -> Result<()> {
    let (open, gate) = tokio::sync::watch::channel(false);
    let (mut other, asked, held) = gated_provider("other", &["model-x"], gate).await?;
    other.credential = Credential::None;
    let before = config_with(vec![other.clone()]);
    let (root, core) = core_with(before.clone(), None);
    let state = core.state.clone();
    // The completed lookup must beat an expired entry even when it can no
    // longer publish into the cache shared with the new configuration.
    state
        .catalog
        .relist(&before, &[json!({"id":"other/obsolete"})], &[])
        .await;
    state.catalog.listed.lock().as_mut().unwrap().loaded -= LISTING_TTL;
    let lookup = tokio::spawn(async move { state.catalog.resolve(&before, "model-x").await });
    eventually("nickname lookup started", || {
        asked.load(Ordering::SeqCst) == 1
    })
    .await;
    let keyed = Provider::new(
        "keyed",
        Api::Chat,
        "http://127.0.0.1:1/v1",
        Credential::Token("new".into()),
    );
    crate::config::patch_at_keeping_keys_in(
        &core,
        Arc::new(crate::api_keys::MemorySecrets::default()),
        &root.path().join("config.toml"),
        json!({"providers":[other, keyed]}),
    )?;
    open.send_replace(true);
    assert_eq!(lookup.await??.as_deref(), Some("other/model-x"));
    held.abort();
    Ok(())
}

#[tokio::test]
async fn a_provider_is_checked_before_it_is_saved_with_the_key_typed_for_it() {
    let server =
        ModelServer::serving(&[("chat-1", "vendor"), ("text-embedding-3", "vendor")]).await;
    let catalog = Catalog::default();
    let none = config_with(Vec::new());
    // A provider no configuration has: its listing, as the picker would
    // offer it, and nothing saved.
    let typed = json!({
        "id": "typed", "name": "Typed", "preset": "custom", "api": "chat",
        "baseUrl": server.base_url, "credential": "token:typed-secret",
    });
    let answer = crate::app::check_provider(&none, &catalog, typed.clone())
        .await
        .unwrap();
    assert_eq!(answer, json!({"models": ["chat-1"]}));
    assert!(server.requests.lock()[0].contains("Bearer typed-secret"));
    // The listing that answered serves the provider once it is saved.
    let saved: Provider = serde_json::from_value(typed).unwrap();
    let listings = server.listings();
    catalog.models(&saved, false).await.unwrap();
    assert_eq!(server.listings(), listings);

    // A stored key reads as `token` beside a `tokenId`: the saved one is used.
    let mut stored = server.provider("stored", Api::Chat);
    stored.credential = Credential::Token("stored-secret".into());
    let config = config_with(vec![stored]);
    let shown = json!({
        "id": "stored", "api": "chat", "baseUrl": server.base_url,
        "credential": "token", "tokenId": "0123",
    });
    let answer = crate::app::check_provider(&config, &catalog, shown.clone())
        .await
        .unwrap();
    assert_eq!(answer["models"], json!(["chat-1"]), "{answer}");
    assert!(
        server
            .requests
            .lock()
            .last()
            .unwrap()
            .contains("Bearer stored-secret")
    );
    let answer = crate::app::check_provider(&none, &catalog, shown)
        .await
        .unwrap();
    assert!(
        answer["error"]
            .as_str()
            .unwrap()
            .contains("No key is stored")
    );

    // Why a provider cannot be listed, in words Settings sorts.
    let refused = ModelServer::start(
        "401 Unauthorized",
        "Content-Type: application/json\r\n",
        r#"{"error":{"message":"Incorrect API key provided"}}"#,
    )
    .await;
    let check = |base_url: &str, credential: &str| json!({"id": "checked", "api": "chat", "baseUrl": base_url, "credential": credential});
    let error = |answer: Value| answer["error"].as_str().unwrap().to_owned();
    let refusal = error(
        crate::app::check_provider(&none, &catalog, check(&refused.base_url, "token:bad"))
            .await
            .unwrap(),
    );
    assert!(refusal.contains("HTTP 401"), "{refusal}");
    assert!(refusal.contains("Incorrect API key provided"), "{refusal}");
    let unset = error(
        crate::app::check_provider(
            &none,
            &catalog,
            check(&server.base_url, "env:RIVER_PILOT_TEST_UNSET_CHECK_KEY"),
        )
        .await
        .unwrap(),
    );
    assert!(
        unset.contains("RIVER_PILOT_TEST_UNSET_CHECK_KEY"),
        "{unset}"
    );
    let address = error(
        crate::app::check_provider(&none, &catalog, check("not a url", "none"))
            .await
            .unwrap(),
    );
    assert!(address.contains("baseUrl is not a URL"), "{address}");
    // A provider that answers nothing: every connection to it is reset, and
    // its port is held for the whole check, so no other test's server can
    // take it and answer in its place.
    let refusing = Refusing::start().await;
    let unreachable = error(
        crate::app::check_provider(&none, &catalog, check(&refusing.base_url, "none"))
            .await
            .unwrap(),
    );
    assert!(
        unreachable.contains("request to models failed"),
        "{unreachable}"
    );
}

/// A server that answers no request: it keeps its port for as long as it
/// lives and resets each connection as it arrives, before reading anything.
/// A port merely freed would refuse a connection too, but another test's
/// server could take it meanwhile and answer in its place. A port bound
/// without listening is no stand-in: macOS drops a connection to it rather
/// than refusing it, and the client waits out its connect timeout.
struct Refusing {
    base_url: String,
    task: JoinHandle<()>,
}

impl Refusing {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                // A zero linger makes the close a reset, not an orderly end.
                let _ = socket.set_zero_linger();
                drop(socket);
            }
        });
        Self { base_url, task }
    }
}

impl Drop for Refusing {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn a_check_counts_a_providers_models_as_the_model_list_does() {
    // A server that lists a model twice, a family that cannot chat, and a
    // dated snapshot of a model it also lists: the check and the picker
    // count the same models.
    let server = ModelServer::serving(&[
        ("chat-1", "vendor"),
        ("chat-1", "vendor"),
        ("chat-2", "vendor"),
        ("text-embedding-3", "vendor"),
        ("gpt-5.5", "vendor"),
        ("gpt-5.5-2026-01-01", "vendor"),
    ])
    .await;
    let typed = json!({
        "id": "typed", "api": "chat", "baseUrl": server.base_url,
        "credential": "token:typed-secret",
    });
    let checked =
        crate::app::check_provider(&config_with(Vec::new()), &Catalog::default(), typed.clone())
            .await
            .unwrap();
    let saved: Provider = serde_json::from_value(typed).unwrap();
    let list = crate::app::models(&config_with(vec![saved]), &Catalog::default(), true)
        .await
        .unwrap();
    let listed: Vec<&str> = list["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|model| model["provider"] == "typed")
        .map(|model| model["model"].as_str().unwrap())
        .collect();
    let mut counted: Vec<&str> = checked["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect();
    counted.sort_unstable();
    assert_eq!(counted, listed);
    assert_eq!(counted, ["chat-1", "chat-2", "gpt-5.5"]);
}

#[tokio::test]
async fn only_an_actor_that_may_save_a_provider_may_check_one() {
    let server = ModelServer::serving(&[("chat-1", "vendor")]).await;
    let (_root, core) = core_with(config_with(Vec::new()), None);
    let check = || crate::session::Request::Backend {
        method: "check_provider".into(),
        params: json!({"provider": {
            "id": "typed", "api": "chat", "baseUrl": server.base_url,
            "credential": "token:typed-secret",
        }}),
    };
    for actor in [
        crate::action::Actor::Agent("thread".into()),
        crate::action::Actor::Peer("hub".into()),
        crate::action::Actor::RemoteControl,
        crate::action::Actor::OnBehalf {
            agent: "chief".into(),
            authority: crate::delegation::Authority::ActsForUser,
        },
    ] {
        assert!(!crate::app::may_check_provider(&actor));
        let refused = crate::session::handle(&core, actor.clone(), check())
            .await
            .unwrap_err();
        assert!(
            format!("{refused:#}").contains("Only this computer's user may check a provider"),
            "{actor:?}: {refused:#}"
        );
        // Refused before anything was sent anywhere.
        assert_eq!(server.listings(), 0, "{actor:?}");
    }
    // The same rule as saving one.
    assert!(crate::action::permitted(
        &crate::action::Actor::User,
        &crate::action::Action::SetConfig { patch: json!({}) }
    ));
    let answer = crate::session::handle(&core, crate::action::Actor::User, check())
        .await
        .unwrap();
    assert_eq!(answer, json!({"models": ["chat-1"]}));
}

#[tokio::test]
async fn a_key_a_server_echoes_never_leaves_the_host() {
    // Made here, so no scan for keys reads it as one.
    let secret = format!("sk-{}", "echo".repeat(6));
    let refused = ModelServer::start(
        "401 Unauthorized",
        "Content-Type: application/json\r\n",
        &format!(r#"{{"error":{{"message":"Incorrect API key provided: {secret}"}}}}"#),
    )
    .await;
    let catalog = Catalog::default();
    let typed = json!({
        "id": "typed", "api": "chat", "baseUrl": refused.base_url,
        "credential": format!("token:{secret}"),
    });
    let answer = crate::app::check_provider(&config_with(Vec::new()), &catalog, typed.clone())
        .await
        .unwrap();
    let error = answer["error"].as_str().unwrap();
    assert!(!error.contains(&secret), "{error}");
    assert!(
        error.contains("Incorrect API key provided: [key]"),
        "{error}"
    );
    // Nor does the model list, for a provider saved with it.
    let saved: Provider = serde_json::from_value(typed).unwrap();
    let list = crate::app::models(&config_with(vec![saved]), &catalog, true)
        .await
        .unwrap();
    let listed = list["errors"][0]["error"].as_str().unwrap();
    assert!(!listed.contains(&secret), "{listed}");
    assert!(listed.contains("[key]"), "{listed}");
}

#[tokio::test]
async fn reviewer_effort_keeps_a_level_the_provider_takes() {
    let server = ModelServer::serving(&[]).await;
    let mut wide = server.provider("wide", Api::Responses);
    wide.dialect.efforts = ["minimal", "low", "medium", "high", "xhigh", "max"]
        .map(str::to_owned)
        .to_vec();
    let mut narrow = server.provider("narrow", Api::Chat);
    narrow.dialect.efforts = vec!["low".into(), "medium".into()];
    let none = server.provider("none", Api::Chat);
    let config = config_with(vec![wide, narrow, none]);
    let catalog = Catalog::default();
    for (model, effort, expected) in [
        ("wide/m", "max", "max"),
        ("wide/m", "xhigh", "xhigh"),
        ("wide/m", "", ""),
        ("narrow/m", "xhigh", "medium"),
        ("narrow/m", "low", "low"),
        // A provider that takes no effort, or a model with no route,
        // leaves it as given; requests drop what the provider does not take.
        ("none/m", "high", "high"),
        ("unrouted", "high", "high"),
    ] {
        assert_eq!(
            catalog
                .reviewer_effort(&config, model, effort.to_owned())
                .await,
            expected,
            "{model} {effort}"
        );
    }
}

#[tokio::test]
async fn the_connection_check_probes_the_default_model_then_any_listed_one() {
    let server = ModelServer::serving(&[("listed-model", "x")]).await;
    let mut config = config_with(vec![server.provider("only", Api::Chat)]);
    config.default_model = "only/default-model".into();
    let (_root, core) = core_with(config, None);
    let ready = check_connection(&core).await.unwrap();
    assert_eq!(ready["provider"], "only");
    assert!(
        ["only/default-model", "only/listed-model"].contains(&ready["model"].as_str().unwrap()),
        "{ready}"
    );

    let denied = ModelServer::start(
        "401 Unauthorized",
        "Content-Type: application/json\r\n",
        r#"{"error":{"message":"denied"}}"#,
    )
    .await;
    let mut config = config_with(vec![Provider::new(
        "denied",
        Api::Chat,
        denied.base_url.clone(),
        Credential::Token("k".into()),
    )]);
    config.default_model = "denied/default-model".into();
    let (_root, core) = core_with(config, None);
    let error = check_connection(&core).await.unwrap_err().to_string();
    assert!(error.contains("No provider is ready"), "{error}");
    assert!(
        error.contains("default:") && error.contains("denied:"),
        "{error}"
    );
}

#[tokio::test]
async fn routes_follow_provider_changes_made_while_listing() {
    let server = ModelServer::serving(&[("m", "x")]).await;
    let first = config_with(vec![
        server.provider("a", Api::Chat),
        server.provider("b", Api::Chat),
    ]);
    let mut changed = first.clone();
    changed.providers.reverse();
    let calls = Mutex::new(0);
    let catalog = Catalog::default();
    // The settings change once mid-route: the route is taken again.
    let route = catalog
        .route_current("m", || {
            let mut calls = calls.lock();
            *calls += 1;
            if *calls == 1 {
                first.clone()
            } else {
                changed.clone()
            }
        })
        .await
        .unwrap();
    assert_eq!(route.provider.id, "b");
    // Settings that never settle give up.
    let flip = Mutex::new(false);
    let error = catalog
        .route_current("m", || {
            let mut flip = flip.lock();
            *flip = !*flip;
            if *flip {
                first.clone()
            } else {
                changed.clone()
            }
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("changed repeatedly"));
}

#[tokio::test]
async fn nicknames_follow_provider_changes_and_keep_only_unchanged_failures() {
    let old = ModelServer::serving(&[("m-1", "x")]).await;
    let new = ModelServer::serving(&[("n-1", "x")]).await;
    let catalog = Catalog::default();
    let first = config_with(vec![old.provider("old", Api::Chat)]);
    assert_eq!(
        catalog.resolve(&first, "m-1").await.unwrap().as_deref(),
        Some("old/m-1")
    );
    // Replacing the provider makes the old references stale at once.
    let second = config_with(vec![new.provider("new", Api::Chat)]);
    assert_eq!(catalog.resolve(&second, "old/m-1").await.unwrap(), None);
    assert_eq!(
        catalog.resolve(&second, "n").await.unwrap().as_deref(),
        Some("new/n-1")
    );
    // A provider whose refresh fails keeps its references only while it is
    // unchanged.
    let both = config_with(vec![
        old.provider("old", Api::Chat),
        new.provider("new", Api::Chat),
    ]);
    let listed = vec![json!({"id": "old/m-1"}), json!({"id": "new/n-1"})];
    catalog.relist(&both, &listed, &[]).await;
    catalog
        .relist(&both, &[json!({"id": "new/n-1"})], &["old"])
        .await;
    assert_eq!(
        catalog.resolve(&both, "m-1").await.unwrap().as_deref(),
        Some("old/m-1")
    );
    let mut moved = both.clone();
    moved.providers[0].base_url = "http://127.0.0.1:9/v1".into();
    catalog
        .relist(&moved, &[json!({"id": "new/n-1"})], &["old"])
        .await;
    assert_eq!(catalog.listed.lock().as_ref().unwrap().ids, ["new/n-1"]);
    // A listing that names nothing clears what resolution had.
    catalog.relist(&moved, &[], &[]).await;
    assert!(catalog.listed.lock().as_ref().unwrap().ids.is_empty());
}

#[tokio::test]
async fn concurrent_fresh_listings_share_one_request() {
    let server = ModelServer::serving(&[("m", "x")]).await;
    let provider = server.provider("p", Api::Chat);
    let catalog = Catalog::default();
    let (first, second) = timeout(Duration::from_secs(3), async {
        tokio::join!(
            catalog.models(&provider, true),
            catalog.models(&provider, true)
        )
    })
    .await
    .unwrap();
    first.unwrap();
    second.unwrap();
    assert_eq!(server.listings(), 1);
    catalog.models(&provider, true).await.unwrap();
    assert_eq!(server.listings(), 2);
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn a_refused_account_or_a_needed_sign_in_asks_the_user() {
    let refusing = ModelServer::start(
        "403 Forbidden",
        "Content-Type: application/json\r\n",
        r#"{"error":{"code":"not_allowed","message":"Not on the access list","retryable":false}}"#,
    )
    .await;
    let mut service = Provider::new(
        "service",
        Api::Responses,
        refusing.base_url.clone(),
        Credential::Token("k".into()),
    );
    service.name = "Service".into();
    let mut seat = service.clone();
    seat.id = "seat".into();
    seat.name = "Seat".into();
    seat.preset = "seat".into();
    seat.credential = Credential::Session("chatgpt".into());
    // Another of the providers one sign-in adds, which its card names as the
    // group the user knows.
    let mut seat_messages = seat.clone();
    seat_messages.id = "seat-messages".into();
    seat_messages.name = "Seat · Messages".into();
    seat_messages.api = Api::Messages;
    let (_root, core) = core_with(config_with(vec![service, seat, seat_messages]), None);
    for model in ["service/m", "seat-messages/m"] {
        let error = probe(&RoutedClient::new(core.clone()), model)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains(if model == "service/m" {
            "Not on the access list (not_allowed)"
        } else {
            "Sign in to ChatGPT"
        }));
    }
    let notices = core.state.notices.lock().clone();
    let titles: Vec<&str> = notices.iter().map(|notice| notice.title.as_str()).collect();
    assert_eq!(titles, ["Service access needed", "Sign in to ChatGPT"]);
    assert!(notices[1].open_providers);
    assert_eq!(notices[1].account.as_deref(), Some("chatgpt"));
    assert!(
        notices[1]
            .text
            .starts_with("Seat needs you signed in to ChatGPT."),
        "{}",
        notices[1].text
    );
    // The card spells out the fix, never the raw error.
    assert!(
        notices
            .iter()
            .all(|notice| !notice.text.contains("not_allowed"))
    );
    // The refusal was not retried, and the seat was never asked.
    assert_eq!(refusing.requests.lock().len(), 1);
}

#[test]
fn a_usage_refusal_card_passes_on_what_the_provider_said() {
    let said = "You're out of extra usage. Add more at claude.ai/settings/usage and keep going.";
    let (title, text) = super::refusal(
        "Claude",
        river_pilot_harness::responses::USAGE_REFUSAL,
        said,
        false,
        false,
    );
    assert_eq!(title, "Claude can't bill your account");
    assert_eq!(
        text,
        format!("{said} Then send the thread a message to retry.")
    );
    // The account refusals keep their own cards.
    assert_eq!(
        super::refusal("Svc", "not_allowed", "ignored", false, false).0,
        "Svc access needed"
    );
}

/// One vendor's server in `Coexisting`: its provider, the model it lists,
/// the header line its requests carry, and the answer it refuses inference
/// with while set.
struct Vendor {
    id: String,
    model: String,
    /// Its credential as its requests send it, lowercased.
    header: String,
    /// The credential itself, which no other provider may see.
    secret: String,
    server: ModelServer,
    refusal: Arc<Mutex<Option<String>>>,
}

/// Every kind of provider in one configuration, all usable at once: the
/// hosted service the first-run preset signs in to (`first_run_tests`),
/// OpenRouter, a custom server, OpenAI and Anthropic keys, a second OAuth
/// sign-in of the user's own, and, where the build has it, ChatGPT.
struct Coexisting {
    _root: tempfile::TempDir,
    core: Core,
    hosted: crate::first_run_tests::Stand,
    /// A second OAuth sign-in, apart from the hosted service's.
    oauth: crate::first_run_tests::Stand,
    vendors: Vec<Vendor>,
}

impl Coexisting {
    /// `chatgpt_ready`: whether ChatGPT is signed in, where the build has it.
    async fn new(chatgpt_ready: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let hosted = crate::first_run_tests::stand().await;
        crate::first_run_tests::signed_in_as(&hosted, root.path(), &hosted.preset.sign_in).await;
        let mut providers = hosted.preset.providers.clone();
        let mut sign_ins = BTreeMap::from([(
            hosted.preset.sign_in.clone(),
            hosted.preset.oauth.clone().unwrap(),
        )]);
        let mut vendors = Vec::new();
        for (id, model, header) in [
            ("openrouter", "vendor/routed-model", "authorization: bearer"),
            ("custom", "custom-model", "authorization: bearer"),
            ("openai", "gpt-keyed", "authorization: bearer"),
            ("anthropic", "claude-keyed", "x-api-key:"),
        ] {
            let refusal: Arc<Mutex<Option<String>>> = Arc::default();
            let server = ModelServer::serving_or(&[(model, "vendor")], refusal.clone()).await;
            let mut provider = crate::provider::preset(id).unwrap().providers[0].clone();
            provider.base_url = server.base_url.clone();
            provider.credential = Credential::Token(format!("{id}-key"));
            if id == "custom" {
                provider.name = "My server".into();
            }
            providers.push(provider);
            vendors.push(Vendor {
                id: id.into(),
                model: model.into(),
                header: format!("{header} {id}-key"),
                secret: format!("{id}-key"),
                server,
                refusal,
            });
        }
        let oauth = {
            let stand = crate::first_run_tests::stand().await;
            // Its tokens read apart from the hosted service's (`access-1`).
            stand.service.lock().issued = 500;
            crate::first_run_tests::signed_in_as(&stand, root.path(), "oauth").await;
            sign_ins.insert("oauth".into(), stand.preset.oauth.clone().unwrap());
            let refusal: Arc<Mutex<Option<String>>> = Arc::default();
            let server =
                ModelServer::serving_or(&[("oauth-account-model", "vendor")], refusal.clone())
                    .await;
            let mut provider = Provider::new(
                "oauth",
                Api::Messages,
                server.base_url.clone(),
                Credential::Session("oauth".into()),
            );
            provider.name = "OAuth".into();
            providers.push(provider);
            let token_501 = crate::first_run_tests::access_token_for("subject-a", 501);
            vendors.push(Vendor {
                id: "oauth".into(),
                model: "oauth-account-model".into(),
                header: format!("authorization: bearer {}", token_501.to_ascii_lowercase()),
                secret: token_501,
                server,
                refusal,
            });
            stand
        };
        #[cfg(river_pilot_chatgpt_sign_in)]
        {
            let refusal: Arc<Mutex<Option<String>>> = Arc::default();
            let server = ModelServer::serving_or(&[], refusal.clone()).await;
            let mut provider = crate::provider::preset("chatgpt").unwrap().providers[0].clone();
            provider.base_url = server.base_url.clone();
            let model = provider.models.fixed[0].clone();
            providers.push(provider);
            vendors.push(Vendor {
                id: "chatgpt".into(),
                model,
                header: "authorization: bearer test-access".into(),
                secret: "test-access".into(),
                server,
                refusal,
            });
        }
        let config = Config {
            providers,
            sign_ins,
            ..Config::default()
        };
        let core = core_in(
            root.path(),
            config,
            cfg!(river_pilot_chatgpt_sign_in).then_some(chatgpt_ready),
        );
        Self {
            _root: root,
            core,
            hosted,
            oauth,
            vendors,
        }
    }

    fn vendor(&self, id: &str) -> &Vendor {
        self.vendors.iter().find(|vendor| vendor.id == id).unwrap()
    }

    /// The hosted service's Responses provider and a model it lists.
    fn hosted_model(&self) -> String {
        let provider = self
            .hosted
            .preset
            .providers
            .iter()
            .find(|provider| provider.api == Api::Responses)
            .unwrap();
        format!("{}/gpt-fixture", provider.id)
    }

    /// The model list as the picker asks for it, listed afresh.
    async fn list(&self) -> Value {
        let config = self.core.state.config.lock().clone();
        crate::app::models(&config, &self.core.state.catalog, true)
            .await
            .unwrap()
    }
}

/// One turn on `model` through `client`, as a thread runs it.
async fn turn(client: &RoutedClient, model: &str) -> anyhow::Result<()> {
    turn_saying(client, model, "hi").await
}

async fn turn_saying(client: &RoutedClient, model: &str, text: &str) -> anyhow::Result<()> {
    let request = Request {
        model: model.to_owned(),
        instructions: String::new(),
        input: vec![river_pilot_harness::Item::user_text(text)],
        tools: Vec::new(),
        effort: None,
        thread: Some("thread".into()),
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    let (sink, mut events) = mpsc::channel(64);
    let (result, ()) = tokio::join!(client.stream(&request, sink), async {
        while events.recv().await.is_some() {}
    });
    result.map(|_| ())
}

/// A provider's large requests are compressed while its service's model list
/// says it takes zstd, on every wire API but Chat Completions, until it
/// refuses one.
#[tokio::test]
async fn a_model_list_says_whether_its_provider_is_sent_zstd() {
    let zstd = |request: &str| request.contains("\r\ncontent-encoding: zstd\r\n");
    let told: Arc<Mutex<Option<&str>>> = Arc::default();
    let refusing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (says, refuses) = (told.clone(), refusing.clone());
    let server = ModelServer::respond(move |request| {
        let mut status = "200 OK";
        let (kind, header, body) = if request.starts_with("GET ") {
            let header = says.lock().map_or_else(String::new, |value| {
                format!("X-River-Pilot-Request-Encoding: {value}\r\n")
            });
            // One list reads as an OpenAI-shaped one and as Google's own.
            let list = json!({
                "data": [{"id": "m", "owned_by": "vendor"}],
                "models": [{"name": "models/m", "supportedGenerationMethods": ["generateContent"]}],
            })
            .to_string();
            ("application/json", header, list)
        } else if refuses.load(Ordering::Relaxed) && zstd(request) {
            status = "415 Unsupported Media Type";
            ("text/plain", String::new(), "send none".to_owned())
        } else {
            ("text/event-stream", String::new(), completed(request))
        };
        format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: {kind}\r\n{header}\r\n{body}",
            body.len()
        )
    })
    .await;
    let mut providers = vec![
        server.provider("native", Api::Interactions),
        server.provider("chat", Api::Chat),
    ];
    // Three more share one list, as a hosted service's do.
    for (id, api) in [
        ("responses", Api::Responses),
        ("messages", Api::Messages),
        ("interactions", Api::Interactions),
    ] {
        let mut provider = server.provider(id, api);
        provider.credential = Credential::Token("shared-key".into());
        provider.models.url = Some(format!("{}/models", server.base_url));
        providers.push(provider);
    }
    let (_root, core) = core_with(config_with(providers.clone()), None);
    let list = async || {
        let config = core.state.config.lock().clone();
        crate::app::models(&config, &core.state.catalog, true)
            .await
            .unwrap()
    };
    // Whether each request `id` sent for one turn was compressed.
    let words = "a long conversation ".repeat(2_000);
    let sent = async |client: &RoutedClient, id: &str| {
        let before = server.posts().len();
        turn_saying(client, &format!("{id}/m"), &words)
            .await
            .unwrap();
        let posts = server.posts().split_off(before);
        assert!(
            posts
                .iter()
                .all(|(_, body)| body.to_string().contains(&words))
        );
        posts
            .iter()
            .map(|(head, _)| zstd(&format!("{head}\r\n")))
            .collect::<Vec<_>>()
    };
    let clients: Vec<_> = (providers.iter())
        .map(|provider| (provider.id.as_str(), RoutedClient::new(core.clone())))
        .collect();
    for value in [None, Some("zstd"), Some("br"), Some("zstd"), None] {
        *told.lock() = value;
        list().await;
        for (id, client) in &clients {
            let compressed = value == Some("zstd") && *id != "chat";
            assert_eq!(sent(client, id).await, [compressed], "{id}: {value:?}");
        }
    }

    // The service is rolled back after its list was read. Providers that
    // share a list share what the first refusal showed.
    *told.lock() = Some("zstd");
    list().await;
    refusing.store(true, Ordering::Relaxed);
    for (id, expected) in [
        ("responses", &[true, false][..]),
        ("messages", &[false]),
        ("interactions", &[false]),
        ("native", &[true, false]),
        ("native", &[false]),
    ] {
        let client = &clients.iter().find(|(name, _)| *name == id).unwrap().1;
        assert_eq!(sent(client, id).await, expected, "{id}");
    }
    refusing.store(false, Ordering::Relaxed);
    for (id, client) in &clients {
        assert_eq!(sent(client, id).await, [false], "{id}: not listed again");
    }
    list().await;
    for (id, client) in &clients {
        assert_eq!(sent(client, id).await, [*id != "chat"], "{id}: listed");
    }
}

/// A provider's requests are held to the limit its service's model list says,
/// whichever wire API reads the list. One that says none is sent everything.
#[tokio::test]
async fn a_model_list_sets_how_large_a_request_its_provider_is_sent() {
    let told: Arc<Mutex<Option<u64>>> = Arc::default();
    let says = told.clone();
    let server = ModelServer::respond(move |request| {
        let (kind, limit, body) = if request.starts_with("GET ") {
            let limit = says.lock().map_or_else(String::new, |limit| {
                format!("X-River-Pilot-Max-Request-Bytes: {limit}\r\n")
            });
            // One list reads as an OpenAI-shaped one and as Google's own.
            let list = json!({
                "data": [{"id": "m", "owned_by": "vendor"}],
                "models": [{"name": "models/m", "supportedGenerationMethods": ["generateContent"]}],
            })
            .to_string();
            ("application/json", limit, list)
        } else {
            ("text/event-stream", String::new(), completed(request))
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: {kind}\r\n{limit}\r\n{body}",
            body.len()
        )
    })
    .await;
    let other = ModelServer::serving(&[("m", "vendor")]).await;
    let mut providers = vec![
        other.provider("other", Api::Responses),
        server.provider("native", Api::Interactions),
    ];
    // Three more share one list, as a hosted service's do.
    for (id, api) in [
        ("responses", Api::Responses),
        ("messages", Api::Messages),
        ("interactions", Api::Interactions),
    ] {
        let mut provider = server.provider(id, api);
        provider.credential = Credential::Token("shared-key".into());
        provider.models.url = Some(format!("{}/models", server.base_url));
        providers.push(provider);
    }
    let (_root, core) = core_with(config_with(providers.clone()), None);
    let list = async || {
        let config = core.state.config.lock().clone();
        crate::app::models(&config, &core.state.catalog, true)
            .await
            .unwrap()
    };
    let limits = || {
        providers
            .iter()
            .map(|provider| core.state.catalog.max_request_bytes(provider))
            .collect::<Vec<_>>()
    };
    assert_eq!(limits(), [None; 5], "not listed yet");

    // Even "hi" is over ten bytes. Clients made under one limit follow the
    // next.
    let clients: Vec<_> = (providers[1..].iter())
        .map(|provider| (&provider.id, RoutedClient::new(core.clone())))
        .collect();
    for (limit, sent) in [
        (None, true),
        (Some(10), false),
        (Some(100_000), true),
        (Some(10), false),
        (None, true),
    ] {
        *told.lock() = limit;
        list().await;
        assert_eq!(limits(), [None, limit, limit, limit, limit]);
        for (id, client) in &clients {
            let before = server.posts().len();
            let result = turn(client, &format!("{id}/m")).await;
            assert_eq!(server.posts().len() - before, usize::from(sent), "{id}");
            match result {
                Ok(()) => assert!(sent, "{id}"),
                Err(error) => assert!(
                    matches!(
                        error.downcast_ref(),
                        Some(RequestError::OverSizeLimit { limit: 10, .. })
                    ),
                    "{id}: {error:#}"
                ),
            }
        }
        turn(&RoutedClient::new(core.clone()), "other/m")
            .await
            .unwrap();
    }
}

fn listed<'a>(list: &'a Value, provider: &str) -> Vec<&'a str> {
    list["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|model| model["provider"] == provider)
        .map(|model| model["model"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn every_kind_of_provider_lists_its_models_side_by_side() {
    let all = Coexisting::new(true).await;
    let list = all.list().await;
    assert_eq!(list["errors"], json!([]), "{list}");
    assert_eq!(list["unavailable"], json!([]), "{list}");
    let config = all.core.state.config.lock().clone();
    // Each provider lists its own models, named as Settings names it.
    for provider in &config.providers {
        assert!(
            list["models"].as_array().unwrap().iter().any(|model| {
                model["provider"] == provider.id.as_str()
                    && model["providerName"] == provider.display_name()
            }),
            "{} lists nothing: {list}",
            provider.id
        );
    }
    for vendor in &all.vendors {
        assert!(
            listed(&list, &vendor.id).contains(&vendor.model.as_str()),
            "{}",
            vendor.id
        );
    }
    let expected = 8 + usize::from(cfg!(river_pilot_chatgpt_sign_in));
    assert_eq!(config.providers.len(), expected);
}

#[tokio::test]
async fn each_turn_goes_to_its_provider_with_its_credential_alone() {
    let all = Coexisting::new(true).await;
    // One thread switches between providers' models from turn to turn.
    let client = RoutedClient::new(all.core.clone());
    let mut turns: Vec<String> = all
        .vendors
        .iter()
        .map(|vendor| format!("{}/{}", vendor.id, vendor.model))
        .collect();
    turns.insert(1, all.hosted_model());
    turns.push(turns[0].clone());
    for model in &turns {
        turn(&client, model)
            .await
            .unwrap_or_else(|error| panic!("{model}: {error:#}"));
    }
    let hosted_token = crate::first_run_tests::access_token_for("subject-a", 1);
    let hosted_bearer = format!("Bearer {hosted_token}");
    let secrets: Vec<&str> = all
        .vendors
        .iter()
        .map(|vendor| vendor.secret.as_str())
        .chain([hosted_token.as_str()])
        .collect();
    for vendor in &all.vendors {
        let posts = vendor.server.posts();
        let expected = turns
            .iter()
            .filter(|model| **model == format!("{}/{}", vendor.id, vendor.model))
            .count();
        assert_eq!(posts.len(), expected, "{}", vendor.id);
        for (head, body) in posts {
            let head = head.to_ascii_lowercase();
            assert!(head.contains(&vendor.header), "{}: {head}", vendor.id);
            assert_eq!(body["model"], vendor.model.as_str());
            for secret in secrets.iter().filter(|secret| **secret != vendor.secret) {
                assert!(
                    !head.contains(&secret.to_ascii_lowercase())
                        && !body.to_string().contains(secret),
                    "{} saw {secret}",
                    vendor.id
                );
            }
        }
    }
    // The hosted service saw its own session's token and nothing else.
    let service = all.hosted.service.lock();
    let bearers: Vec<&str> = service
        .inference
        .iter()
        .map(|(bearer, _)| bearer.as_str())
        .collect();
    assert_eq!(bearers, [hosted_bearer.as_str()]);
    for request in &service.inference_requests {
        for secret in secrets
            .iter()
            .filter(|secret| **secret != hosted_token.as_str())
        {
            assert!(!request.contains(secret), "the hosted service saw {secret}");
        }
    }
}

#[tokio::test]
async fn a_failing_or_signed_out_provider_leaves_the_others_working() {
    let all = Coexisting::new(false).await;
    let client = RoutedClient::new(all.core.clone());
    let keyed = ["openrouter", "custom", "openai", "anthropic"];
    let others_work = |list: &Value| {
        for id in keyed {
            assert_eq!(listed(list, id), [all.vendor(id).model.as_str()], "{id}");
        }
    };

    // Signed out: ChatGPT lists nothing, the list says why, and fails nothing.
    let list = all.list().await;
    assert_eq!(list["errors"], json!([]), "{list}");
    others_work(&list);
    if cfg!(river_pilot_chatgpt_sign_in) {
        assert!(listed(&list, "chatgpt").is_empty());
        let unavailable = list["unavailable"].as_array().unwrap();
        assert_eq!(unavailable.len(), 1, "{list}");
        assert_eq!(unavailable[0]["provider"], "chatgpt");
        assert_eq!(unavailable[0]["providerName"], "ChatGPT");
        assert!(
            unavailable[0]["reason"]
                .as_str()
                .unwrap()
                .contains("Sign in to ChatGPT"),
            "{list}"
        );
    } else {
        assert_eq!(list["unavailable"], json!([]));
    }

    // Not live: the hosted service answers 503 `not_live`. Its providers say
    // so in its own words; every other provider still lists and answers.
    let not_live = json!({"error": {
        "code": "not_live",
        "message": "Inference is not live yet.",
        "retryable": true,
    }});
    all.hosted.service.lock().listing_answer = Some((503, Vec::new(), not_live.clone()));
    let list = all.list().await;
    others_work(&list);
    turn(&client, "openrouter/vendor/routed-model")
        .await
        .unwrap();
    let errors = list["errors"].as_array().unwrap();
    assert_eq!(errors.len(), all.hosted.preset.providers.len(), "{list}");
    let lead = &all.hosted.preset.providers[0];
    for (error, provider) in errors.iter().zip(&all.hosted.preset.providers) {
        assert_eq!(error["provider"], provider.id.as_str());
        assert_eq!(error["providerName"], provider.display_name());
        // One sign-in's providers fail as one group, which reads once.
        assert_eq!(error["group"], lead.id.as_str());
        assert_eq!(error["groupName"], lead.display_name());
        let said = error["error"].as_str().unwrap();
        assert!(
            said.contains("Inference is not live yet. (not_live)"),
            "{said}"
        );
        assert!(!said.contains("{\""), "the reason, not the body: {said}");
    }
    {
        let mut service = all.hosted.service.lock();
        service.listing_answer = None;
        service.inference_answer = Some((503, Vec::new(), not_live));
    }
    let error = turn(&client, &all.hosted_model()).await.unwrap_err();
    assert!(format!("{error:#}").contains("not_live"), "{error:#}");
    turn(&client, "openrouter/vendor/routed-model")
        .await
        .unwrap();
    turn(&client, "openai/gpt-keyed").await.unwrap();
    all.hosted.service.lock().inference_answer = None;
    turn(&client, &all.hosted_model()).await.unwrap();

    // Quota spent at OpenRouter: final at once, and the next provider answers.
    let openrouter = all.vendor("openrouter");
    *openrouter.refusal.lock() = Some(answer(
        "429 Too Many Requests",
        "",
        &json!({"error": {"code": "quota_exhausted", "message": "Out of credit.", "retryable": true}}),
    ));
    let before = openrouter.server.posts().len();
    let error = turn(&client, "openrouter/vendor/routed-model")
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<RequestError>(),
            Some(RequestError::Terminal(_))
        ),
        "{error:#}"
    );
    assert_eq!(openrouter.server.posts().len(), before + 1, "not retried");
    turn(&client, "anthropic/claude-keyed").await.unwrap();
    *openrouter.refusal.lock() = None;
    turn(&client, "openrouter/vendor/routed-model")
        .await
        .unwrap();

    // Expired: the second OAuth account's token is refused and its refresh too.
    // Its turn fails asking for a sign-in, its models leave the list, which
    // says to sign in again, and the others keep working.
    all.oauth.service.lock().refresh_tokens.clear();
    *all.vendor("oauth").refusal.lock() = Some(answer(
        "401 Unauthorized",
        "WWW-Authenticate: Bearer error=\"invalid_token\"\r\n",
        &json!({"error": {"type": "authentication_error", "message": "expired"}}),
    ));
    let error = turn(&client, "oauth/oauth-account-model")
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("again"), "{error:#}");
    let list = all.list().await;
    others_work(&list);
    assert!(listed(&list, "oauth").is_empty(), "{list}");
    let unavailable = list["unavailable"].as_array().unwrap();
    assert!(
        unavailable.iter().any(|entry| entry["provider"] == "oauth"
            && entry["reason"].as_str().unwrap().contains("Sign in to")),
        "{list}"
    );
    turn(&client, "custom/custom-model").await.unwrap();
}

#[tokio::test]
async fn first_run_finishes_on_any_provider_while_the_hosted_one_is_not_live() {
    let all = Coexisting::new(true).await;
    all.hosted.service.lock().sharing = Some(json!({"version": 1, "offered": false}));
    crate::sharing::offers_in(&all.core, std::slice::from_ref(&all.hosted.preset)).await;
    all.hosted.service.lock().inference_answer = Some((
        503,
        Vec::new(),
        json!({"error": {"code": "not_live", "message": "Inference is not live yet.", "retryable": true}}),
    ));
    // Welcome's connection check: another provider answers, so setup ends.
    let answered = check_connection(&all.core).await.unwrap();
    let provider = answered["provider"].as_str().unwrap();
    assert!(
        all.hosted
            .preset
            .providers
            .iter()
            .all(|hosted| hosted.id != provider),
        "{answered}"
    );
    // With the hosted service alone, the check fails and says why.
    let alone = Config {
        providers: all.hosted.preset.providers.clone(),
        ..all.core.state.config.lock().clone()
    };
    *all.core.state.config.lock() = alone;
    let error = check_connection(&all.core).await.unwrap_err();
    assert!(format!("{error:#}").contains("not_live"), "{error:#}");
}

#[tokio::test]
async fn a_config_naming_no_providers_keeps_a_signed_in_chatgpt_account() {
    // Signed in, signed in but asked to sign in again, never signed in.
    for (session, kept) in [(Some(true), true), (Some(false), true), (None, false)] {
        let config = Config {
            provider_source: crate::provider::Source::Defaults,
            ..Config::default()
        };
        let (_root, core) = core_with(config, session);
        let providers = core.state.config.lock().providers.clone();
        // Where the build has ChatGPT's preset.
        let kept = kept && crate::provider::preset("chatgpt").is_some();
        assert_eq!(
            providers.iter().any(|provider| provider.id == "chatgpt"),
            kept,
            "{session:?}"
        );
        // Every other provider it starts with reads a key that is set.
        for provider in providers.iter().filter(|provider| provider.id != "chatgpt") {
            assert!(
                crate::provider::set_up(provider, crate::provider::env_set, |_| false),
                "{}",
                provider.id
            );
        }
    }
    // A saved list is the file's, as it is.
    let config = Config {
        providers: vec![Provider::new(
            "hosted",
            Api::Chat,
            "http://127.0.0.1:1/v1",
            Credential::None,
        )],
        provider_source: crate::provider::Source::Saved,
        ..Config::default()
    };
    let (_root, core) = core_with(config, Some(true));
    let ids: Vec<String> = core
        .state
        .config
        .lock()
        .providers
        .iter()
        .map(|provider| provider.id.clone())
        .collect();
    assert_eq!(ids, ["hosted"]);
}

#[tokio::test]
async fn first_start_resolves_an_installer_default_on_a_non_gpt_host() -> Result<()> {
    for omitted in [false, true] {
        let local = ModelServer::serving(&[("text-embedding-1", "x"), ("local-agent", "x")]).await;
        let mut config = config_with(vec![local.provider("local", Api::Chat)]);
        config.default_model = "gpt-5.5".into();
        let (root, core) = core_with(config, None);
        let thread = if omitted {
            create_without_model(&core, root.path()).await?
        } else {
            create(&core, root.path(), "gpt-5.5").await?
        };
        assert_eq!(thread["model"], "local/local-agent");
        assert_eq!(local.listings(), 1);
        assert!(local.posts().is_empty());
    }
    Ok(())
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn first_start_excludes_the_old_chatgpt_pick_but_preserves_a_pin() -> Result<()> {
    let preset = crate::provider::preset("chatgpt").unwrap();
    let mut legacy = preset.providers[0].clone();
    legacy.models.fixed = ["gpt-6.2-astra", "gpt-6-astra", "gpt-5.5", "gpt-5.5-mini"]
        .map(String::from)
        .into();
    let mut config = config_with(vec![legacy]);
    config.default_model = "gpt-5.5".into();
    let (root, core) = core_with(config.clone(), Some(true));
    let catalog = &core.state.catalog;
    let thread = create(&core, root.path(), "gpt-5.5").await?;
    let replacement = format!("chatgpt/{}", preset.recommended_model);
    assert_ne!(thread["model"], "chatgpt/gpt-5.5");
    assert_eq!(thread["model"], replacement);
    assert!(!ids(&crate::app::models(&config, catalog, true).await?).contains(&"chatgpt/gpt-5.5"));
    config.default_model = "chatgpt/gpt-5.5".into();
    config.default_model_explicit = true;
    *core.state.config.lock() = config.clone();
    let pinned = create(&core, root.path(), &config.default_model).await?;
    assert_eq!(pinned["model"], config.default_model);
    let answer = availability(catalog, &config, &config.default_model).await;
    assert_eq!(answer["available"], false);
    assert_eq!(answer["default"], replacement);
    Ok(())
}

/// The picker offers a ChatGPT sign-in every model its preset names,
/// GPT-6.3 Astra among them, also where the configuration holds a copy of a
/// catalog the preset shipped earlier; a list the user wrote stays theirs.
#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn a_chatgpt_sign_in_is_offered_the_presets_current_models() -> Result<()> {
    let preset = &crate::provider::preset("chatgpt").unwrap().providers[0];
    let current: Vec<&str> = preset.models.fixed.iter().map(String::as_str).collect();
    assert!(current.contains(&"gpt-6.3-astra"), "{current:?}");
    assert!(
        !super::CHATGPT_EARLIER_CATALOGS.contains(&current.as_slice()),
        "the current catalog is listed as an earlier one"
    );
    let offered = async |fixed: &[&str]| -> Result<Vec<String>> {
        let mut provider = preset.clone();
        provider.models.fixed = fixed.iter().map(|id| (*id).to_owned()).collect();
        let config = config_with(vec![provider]);
        let (_root, core) = core_with(config.clone(), Some(true));
        let list = crate::app::models(&config, &core.state.catalog, true).await?;
        Ok(ids(&list).into_iter().map(str::to_owned).collect())
    };
    let expected = offered(&current).await?;
    assert!(
        expected.contains(&"chatgpt/gpt-6.3-astra".to_owned()),
        "{expected:?}"
    );
    for earlier in super::CHATGPT_EARLIER_CATALOGS {
        assert_eq!(offered(earlier).await?, expected, "{earlier:?}");
    }
    assert_eq!(
        offered(&["gpt-6.2-astra"]).await?,
        ["chatgpt/gpt-6.2-astra"]
    );
    Ok(())
}

/// A ChatGPT sign-in is asked what its plan may run, at the Codex backend's
/// own catalog, and the picker offers what that lists after the preset's
/// models: a model OpenAI adds needs no new River Pilot. A model the backend
/// hides is not offered, one the sign-in cannot run stays out, and a listing
/// that fails or does not read takes nothing away.
#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn a_chatgpt_sign_in_is_also_offered_what_its_backend_lists() -> Result<()> {
    let preset = &crate::provider::preset("chatgpt").unwrap().providers[0];
    let fixed: Vec<String> = preset
        .models
        .fixed
        .iter()
        .map(|id| format!("chatgpt/{id}"))
        .collect();
    let catalog = json!({"models": [
        {"slug": "gpt-6.3-astra", "visibility": "list"},
        {"slug": "gpt-7-astra", "visibility": "list"},
        {"slug": "gpt-7-nova"},
        {"slug": "gpt-7-internal", "visibility": "hide"},
        {"slug": "gpt-5.5", "visibility": "list"},
        {"display_name": "nameless", "visibility": "list"},
    ]})
    .to_string();
    let with_new = [
        fixed.clone(),
        vec![
            "chatgpt/gpt-7-astra".to_owned(),
            "chatgpt/gpt-7-nova".to_owned(),
        ],
    ]
    .concat();
    for (status, body, expected) in [
        ("200 OK", catalog.as_str(), &with_new),
        ("200 OK", r#"{"data":[{"id":"gpt-7-astra"}]}"#, &fixed),
        ("404 Not Found", "{}", &fixed),
    ] {
        let server = ModelServer::start(status, "", body).await;
        let mut seat = preset.clone();
        seat.base_url = server.base_url.clone();
        let config = config_with(vec![seat.clone()]);
        let (_root, core) = core_with(config.clone(), Some(true));
        let catalog = &core.state.catalog;
        // Before anything is listed, the fixed models are known.
        let known = |catalog: &Catalog| -> Vec<String> {
            catalog
                .known_models(&seat)
                .unwrap()
                .into_iter()
                .map(|entry| format!("chatgpt/{}", entry.id))
                .collect()
        };
        assert_eq!(known(catalog), fixed, "{status} {body}");
        let list = crate::app::models(&config, catalog, true).await?;
        // The model list sorts; what the catalog knows keeps its order.
        let mut sorted = expected.clone();
        sorted.sort();
        assert_eq!(ids(&list), sorted, "{status} {body}");
        assert_eq!(list["errors"], json!([]), "{status} {body}");
        assert_eq!(&known(catalog), expected, "{status} {body}");
        let requests = server.requests.lock().clone();
        assert!(
            requests[0].starts_with("GET /v1/models?client_version="),
            "{requests:?}"
        );
        assert!(
            requests[0]
                .to_ascii_lowercase()
                .contains("authorization: bearer test-access"),
            "{requests:?}"
        );
    }
    Ok(())
}

/// A default nobody is known to serve is only taken for an account's while
/// what the others list is known: a sign-in whose own listing failed, or is
/// too old, still offers its fixed models, which say nothing of the rest.
#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn a_default_is_one_account_s_only_once_every_other_answered() -> Result<()> {
    let listing = r#"{"models":[{"slug":"gpt-7-astra","visibility":"list"}]}"#;
    for (status, default, only) in [
        ("200 OK", "theirs", true),
        ("200 OK", "gpt-7-astra", false),
        ("404 Not Found", "theirs", false),
    ] {
        let server = ModelServer::start(status, "", listing).await;
        let mut seat = crate::provider::preset("chatgpt").unwrap().providers[0].clone();
        seat.base_url = server.base_url.clone();
        let mut theirs = seat.clone();
        theirs.id = "hosted".into();
        theirs.credential = Credential::Session("hosted".into());
        let mut config = config_with(vec![theirs, seat.clone()]);
        config.default_model = default.into();
        let (_root, core) = core_with(config.clone(), Some(true));
        let catalog = &core.state.catalog;
        assert!(!catalog.only_on(&config, "hosted"), "nothing listed yet");
        crate::app::models(&config, catalog, false).await?;
        assert_eq!(
            catalog.only_on(&config, "hosted"),
            only,
            "{status} {default}"
        );
        let slot = catalog
            .listings
            .lock()
            .get(&catalog.listing_key(&seat))
            .cloned();
        if let Some(old) = slot.unwrap().cached.write().as_mut() {
            old.loaded -= LISTING_TTL;
        }
        assert!(!catalog.only_on(&config, "hosted"), "an old listing");
    }
    Ok(())
}

/// A model only the ChatGPT backend names stays known across a restart,
/// from the listing kept in the data directory: the next start says it is
/// available before it has listed anything.
#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn a_model_the_chatgpt_backend_listed_is_known_after_a_restart() -> Result<()> {
    let server = ModelServer::start(
        "200 OK",
        "",
        r#"{"models":[{"slug":"gpt-7-astra","visibility":"list"}]}"#,
    )
    .await;
    let mut seat = crate::provider::preset("chatgpt").unwrap().providers[0].clone();
    seat.base_url = server.base_url.clone();
    let config = config_with(vec![seat.clone()]);
    let root = tempfile::tempdir()?;
    let earlier = core_in(root.path(), config.clone(), Some(true));
    let list = crate::app::models(&config, &earlier.state.catalog, true).await?;
    assert!(ids(&list).contains(&"chatgpt/gpt-7-astra"), "{list}");
    let asked = server.requests.lock().len();
    // The session file is still there, so the next start is signed in.
    let core = next_start(earlier, root.path(), &config).await?;
    let catalog = &core.state.catalog;
    let known = catalog.known_models(&seat).unwrap();
    assert!(
        known.iter().any(|entry| entry.id == "gpt-7-astra"),
        "{known:?}"
    );
    let answer = availability(catalog, &config, "chatgpt/gpt-7-astra").await;
    assert_eq!(answer["available"], true, "{answer}");
    assert_eq!(server.requests.lock().len(), asked, "nothing was listed");
    Ok(())
}

#[tokio::test]
async fn first_start_uses_a_healthy_local_catalog_despite_a_failed_listing() -> Result<()> {
    let broken = ModelServer::start("401 Unauthorized", "", "{}").await;
    let local = ModelServer::serving(&[("local-agent", "x")]).await;
    // Creation refreshes the workspace asynchronously. Removing the first
    // folder during the second case can send a workspace error to its agent.
    let mut roots = Vec::new();
    for first in [true, false] {
        let mut providers = vec![
            broken.provider("down", Api::Chat),
            local.provider("local", Api::Chat),
        ];
        if !first {
            providers.reverse();
        }
        let config = config_with(providers);
        let (root, core) = core_with(config.clone(), None);
        let thread = create(&core, root.path(), &config.default_model).await?;
        assert_eq!(thread["model"], "local/local-agent");
        roots.push(root);
    }
    assert!(local.posts().is_empty());
    assert!(broken.posts().is_empty());
    Ok(())
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn first_start_and_existing_threads_respect_the_original_provider_boundary() -> Result<()> {
    let preset = crate::provider::preset("chatgpt").unwrap();
    let api = ModelServer::serving(&[("gpt-5.5", "x")]).await;
    for earlier in ["local-agent", "gpt-5.5"] {
        let local = ModelServer::serving(&[(earlier, "x")]).await;
        let mut config = config_with(vec![
            local.provider("local", Api::Chat),
            preset.providers[0].clone(),
            api.provider("paid", Api::Responses),
        ]);
        config.default_model = "gpt-5.5".into();
        let (root, core) = core_with(config.clone(), Some(true));
        let catalog = &core.state.catalog;
        let thread = create(&core, root.path(), &config.default_model).await?;
        let local_serves = earlier == "gpt-5.5";
        let expected = if local_serves {
            "local/gpt-5.5".to_string()
        } else {
            format!("chatgpt/{}", preset.recommended_model)
        };
        assert_eq!(thread["model"], expected);
        assert_eq!(
            availability(catalog, &config, "gpt-5.5").await["available"],
            local_serves
        );
        let route = catalog.route(&config, "gpt-5.5").await;
        if local_serves {
            assert_eq!(route?.provider.id, "local");
        } else {
            assert!(route.is_err());
        }
        assert_eq!(
            catalog.route(&config, "paid/gpt-5.5").await?.provider.id,
            "paid"
        );
        config.default_model_explicit = true;
        *core.state.config.lock() = config.clone();
        let pinned = create(&core, root.path(), &config.default_model).await?;
        assert_eq!(
            pinned["model"],
            if local_serves {
                "local/gpt-5.5"
            } else {
                "chatgpt/gpt-5.5"
            }
        );
    }
    assert!(api.posts().is_empty());
    Ok(())
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn first_start_does_not_redirect_explicit_names_or_block_a_local_default() -> Result<()> {
    let chat = crate::provider::preset("chatgpt").unwrap().providers[0].clone();
    let mut paid = Provider::new(
        "paid",
        Api::Responses,
        "https://api.example.test",
        Credential::Token("fixture".into()),
    );
    paid.models.fixed = vec!["gpt-5.5".into()];
    let mut config = config_with(vec![chat, paid]);
    config.default_model = "another-model".into();
    let (root, core) = core_with(config.clone(), Some(true));
    for model in ["gpt-5.5", "chatgpt/gpt-5.5", "paid/gpt-5.5"] {
        let expected = if model.starts_with("paid/") {
            model
        } else {
            "chatgpt/gpt-5.5"
        };
        assert_eq!(
            core.state.catalog.resolve(&config, model).await?.as_deref(),
            Some(expected)
        );
        assert_eq!(create(&core, root.path(), model).await?["model"], expected);
        config.review.model = model.into();
        let reviewer = core.state.catalog.reviewer(&config).await;
        if model == "paid/gpt-5.5" {
            assert_eq!(reviewer?, model);
        } else {
            assert!(reviewer.is_err(), "unexpected reviewer: {reviewer:?}");
        }
    }
    config.default_model = "gpt-5.5".into();
    let (root, core) = core_with(config.clone(), None);
    assert_eq!(
        create(&core, root.path(), "gpt-5.5").await?["model"],
        "chatgpt/gpt-5.5"
    );
    let server = ModelServer::serving(&[("local-agent", "local")]).await;
    let mut local = server.provider("local", Api::Chat);
    local.credential = Credential::None;
    config.providers.push(local);
    *core.state.config.lock() = config;
    assert_eq!(
        create(&core, root.path(), "gpt-5.5").await?["model"],
        "local/local-agent"
    );
    Ok(())
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn first_start_respects_subscription_priority_without_a_preset_tag() -> Result<()> {
    let api = ModelServer::serving(&[("gpt-5.5", "x")]).await;
    for plan in ["Free", "go", "plus"] {
        let root = tempfile::tempdir()?;
        let mut chatgpt = crate::provider::preset("chatgpt").unwrap().providers[0].clone();
        chatgpt.preset.clear();
        let mut paid = api.provider("paid", Api::Responses);
        paid.preset = "openai".into();
        let mut config = config_with(vec![chatgpt, paid]);
        config.default_model = "claude-opus-5-5".into();
        fs_err::OpenOptions::new().create_new(true).write(true).mode(0o600)
            .open(root.path().join("chatgpt-session.json"))?
            .write_all(json!({"access_token":"fixture", "refresh_token":"fixture", "account_id":"test", "expires_at":u64::MAX, "requires_reauth":false, "plan":plan}).to_string().as_bytes())?;
        let core = core_in(root.path(), config.clone(), None);
        let thread = create(&core, root.path(), &config.default_model).await?;
        assert_eq!(
            thread["model"],
            if plan == "plus" {
                "chatgpt/gpt-6.2-sol"
            } else {
                "chatgpt/gpt-6-luna"
            }
        );
    }
    assert!(api.posts().is_empty());
    Ok(())
}

#[tokio::test]
async fn new_threads_never_take_a_default_no_configured_provider_serves() {
    let server = ModelServer::serving(&[
        ("text-embedding-1", "x"),
        ("hosted-a", "x"),
        ("hosted-b", "x"),
    ])
    .await;
    let mut config = config_with(vec![server.provider("hosted", Api::Responses)]);
    assert_eq!(config.default_model, Config::default().default_model);
    let catalog = Catalog::default();
    // Before anything listed it, only what is known counts: the default.
    assert_eq!(
        catalog.served_default(&config, Asking::Known).await,
        config.default_model
    );
    assert_eq!(server.listings(), 0);
    // The built-in default, which this provider does not list: the first
    // chat model it lists instead.
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        "hosted/hosted-a"
    );
    // Once listed, what is known says as much, without asking again.
    assert_eq!(
        catalog.served_default(&config, Asking::Known).await,
        "hosted/hosted-a"
    );
    assert_eq!(server.listings(), 1);
    // A default it serves stays, named either way.
    for served in ["hosted-b", "hosted/hosted-b"] {
        config.default_model = served.into();
        assert_eq!(catalog.served_default(&config, Asking::List).await, served);
    }
    // One naming a provider that is gone, or a model its provider does not
    // list, does not.
    for unserved in ["gone/hosted-b", "hosted/unlisted"] {
        config.default_model = unserved.into();
        assert_eq!(
            catalog.served_default(&config, Asking::List).await,
            "hosted/hosted-a",
            "{unserved}"
        );
    }
    // With no provider listing anything there is nothing better to offer.
    let empty = ModelServer::serving(&[]).await;
    let mut quiet = config_with(vec![empty.provider("quiet", Api::Chat)]);
    quiet.default_model = "unlisted".into();
    assert_eq!(
        catalog.served_default(&quiet, Asking::List).await,
        "unlisted"
    );
}

#[tokio::test]
async fn new_threads_keep_the_saved_model_across_restarts_and_partial_listings()
-> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("config.toml");
    let saved = "chosen/vendor/model-1";
    fs_err::write(&path, format!("defaultModel = {saved:?}\n"))?;
    let earlier = core_in(root.path(), crate::config::load(&path)?, None);
    // After an update the first provider lists the built-in default, but the
    // chosen provider's first successful response is empty.
    let fallback = ModelServer::serving(&[("claude-opus-5-5", "x")]).await;
    let empty = ModelServer::serving(&[]).await;
    let providers = [
        Provider::new(
            "first",
            Api::Responses,
            &fallback.base_url,
            Credential::None,
        ),
        Provider::new("chosen", Api::Responses, &empty.base_url, Credential::None),
    ];
    crate::config::patch_file(&path, json!({"providers": providers}))?;
    let config = crate::config::load(&path)?;
    let core = next_start(earlier, root.path(), &config).await?;
    let list = crate::app::models(&config, &core.state.catalog, true).await?;
    assert_eq!(ids(&list), ["first/claude-opus-5-5"]);
    assert_eq!(
        crate::remote_control::phone_models(&config, list)["defaultModel"],
        saved
    );
    // Desktop sends the configured id. A phone can omit it.
    assert_eq!(create(&core, root.path(), saved).await?["model"], saved);
    assert_eq!(
        create_without_model(&core, root.path()).await?["model"],
        saved
    );
    let updated = crate::config::patch_file(&path, json!({"defaultEffort": "low"}))?;
    assert_eq!(updated.default_model, saved);
    let previous: Config = toml::from_str(&fs_err::read_to_string(&path)?)?;
    assert_eq!(previous.default_model, saved);
    Ok(())
}

async fn create_without_model(core: &Core, cwd: &std::path::Path) -> anyhow::Result<Value> {
    crate::workflow::execute(
        core,
        &uuid::Uuid::new_v4().to_string(),
        "create",
        json!({"title": "New thread", "cwd": cwd, "humanCreated": true}),
        false,
    )
    .await
}

#[tokio::test]
async fn an_older_installer_seed_keeps_automatic_selection_until_a_model_is_chosen()
-> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("config.toml");
    let server = ModelServer::serving(&[("available", "x")]).await;
    let provider = Provider::new("hosted", Api::Responses, &server.base_url, Credential::None);
    for (saved, expected) in [
        ("claude-opus-5-5", "hosted/available"),
        ("gpt-5.5", "hosted/available"),
        ("hosted/claude-opus-5-5", "hosted/claude-opus-5-5"),
        ("hosted/gpt-5.5", "hosted/gpt-5.5"),
        ("gpt-5.5-custom", "gpt-5.5-custom"),
        ("my-model", "my-model"),
    ] {
        let file = toml::to_string_pretty(&json!({
            "defaultModel": saved, "defaultEffort": "high", "keepAwake": false,
            "signIns": {}, "providers": [&provider],
        }))?;
        fs_err::write(&path, &file)?;
        let config = crate::config::load(&path)?;
        let (dir, core) = core_with(config.clone(), None);
        let catalog = &core.state.catalog;
        crate::app::models(&config, catalog, true).await?;
        assert_eq!(
            catalog.served_default(&config, Asking::Known).await,
            expected
        );
        assert_eq!(create(&core, dir.path(), saved).await?["model"], expected);
        assert_eq!(
            create_without_model(&core, dir.path()).await?["model"],
            expected
        );
        assert_eq!(fs_err::read_to_string(&path)?, file);
    }
    Ok(())
}

#[tokio::test]
async fn a_saved_model_id_is_not_a_nickname_for_a_similarly_named_model() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("config.toml");
    let server = ModelServer::serving(&[("model-10", "x")]).await;
    let provider = Provider::new("hosted", Api::Responses, &server.base_url, Credential::None);
    crate::config::patch_file(&path, json!({"providers": [provider]}))?;
    for (saved, expected) in [
        ("model-1", "model-1"),
        ("hosted/model-1", "hosted/model-1"),
        ("old/model-10", "old/model-10"),
        ("model-10", "hosted/model-10"),
    ] {
        let config = crate::config::patch_file(&path, json!({"defaultModel": saved}))?;
        let (dir, core) = core_with(config, None);
        assert_eq!(create(&core, dir.path(), saved).await?["model"], expected);
    }
    Ok(())
}

#[tokio::test]
async fn the_composer_hears_whether_a_thread_s_model_is_served_and_what_to_offer() {
    let server = ModelServer::serving(&[("hosted-a", "x"), ("hosted-b", "x")]).await;
    let other = ModelServer::serving(&[("other-a", "x")]).await;
    let mut config = config_with(vec![
        server.provider("hosted", Api::Responses),
        other.provider("other", Api::Responses),
    ]);
    config.default_model = "hosted-b".into();
    let catalog = Catalog::default();
    // Served, named either way.
    for served in ["hosted-a", "hosted/hosted-a"] {
        assert_eq!(
            availability(&catalog, &config, served).await,
            json!({"available": true}),
            "{served}"
        );
    }
    // An older build's model nothing here lists, or a provider that is
    // gone, as another host's is: not served, with the default new threads
    // take to offer, and why, naming this host.
    let here = crate::remote_control::computer_name();
    for (unserved, reason) in [
        (
            "claude-opus-5-5",
            format!("No provider on {here} serves claude-opus-5-5."),
        ),
        (
            "gone/hosted-a",
            format!("No provider \"gone\" is configured on {here}."),
        ),
    ] {
        assert_eq!(
            availability(&catalog, &config, unserved).await,
            json!({
                "available": false,
                "reason": reason,
                "waiting": [],
                "default": "hosted-b",
            }),
            "{unserved}"
        );
    }
    // A model routing sends to a provider without its listing, the one it
    // names or the only one, may be served unlisted: unknown, never a block.
    assert_eq!(
        availability(&catalog, &config, "hosted/unlisted").await,
        json!({"available": null})
    );
    let only = config_with(vec![server.provider("hosted", Api::Responses)]);
    assert_eq!(
        availability(&catalog, &only, "claude-opus-5-5").await,
        json!({"available": null})
    );
    // Nothing to offer when the default is not served either: one picks.
    let embeddings = ModelServer::serving(&[("text-embedding-1", "x")]).await;
    let mut embedders = config_with(vec![
        embeddings.provider("embedder", Api::Responses),
        embeddings.provider("embedder-2", Api::Responses),
    ]);
    embedders.default_model = "claude-opus-5-5".into();
    assert_eq!(
        availability(&catalog, &embedders, "claude-opus-5-5").await["default"],
        Value::Null
    );
    // Unknown while a provider that might serve it could not be listed.
    let denied = ModelServer::start(
        "401 Unauthorized",
        "Content-Type: application/json\r\n",
        r#"{"error":{"message":"denied"}}"#,
    )
    .await;
    config.providers.push(Provider::new(
        "denied",
        Api::Chat,
        denied.base_url.clone(),
        Credential::Token("k".into()),
    ));
    assert_eq!(
        availability(&catalog, &config, "claude-opus-5-5").await,
        json!({"available": null})
    );
    // Not served while the provider routing sends it to waits for its
    // sign-in, named or the only one: the window asks for one.
    let catalog = Catalog::default();
    catalog.accounts.register("nobody", Arc::new(Seat(false)));
    let mut waiting = server.provider("waiting", Api::Responses);
    waiting.credential = Credential::Session("nobody".into());
    config.providers = vec![waiting.clone(), other.provider("other", Api::Responses)];
    config.default_model = "other-a".into();
    assert_eq!(
        availability(&catalog, &config, "waiting/hosted-a").await,
        json!({
            "available": false,
            "reason": format!("No provider on {here} serves waiting/hosted-a. Waiting for a sign-in: waiting."),
            "waiting": ["waiting"],
            "default": "other-a",
        })
    );
    let alone = config_with(vec![waiting]);
    assert_eq!(
        availability(&catalog, &alone, "anything").await,
        json!({
            "available": false,
            "reason": format!("No provider on {here} serves anything. Waiting for a sign-in: waiting."),
            "waiting": ["waiting"],
            "default": null,
        })
    );
    // And while its sign-in is not there at all.
    let mut missing = server.provider("missing", Api::Responses);
    missing.credential = Credential::Session("absent".into());
    config.providers = vec![missing.clone(), other.provider("other", Api::Responses)];
    let refused = format!(
        "No provider on {here} serves missing/hosted-a. No sign-in named \"absent\" is available."
    );
    assert_eq!(
        availability(&catalog, &config, "missing/hosted-a").await,
        json!({
            "available": false,
            "reason": refused,
            "waiting": [],
            "default": "other-a",
        })
    );
    let alone = config_with(vec![missing]);
    assert_eq!(
        availability(&catalog, &alone, "anything").await["available"],
        json!(false)
    );
}

#[tokio::test]
async fn the_default_is_the_first_provider_s_recommended_model_or_one_it_lists() {
    let recommended = &crate::provider::preset("openai").unwrap().recommended_model;
    assert!(!recommended.is_empty());
    let first = ModelServer::serving(&[("other", "x"), (recommended, "x")]).await;
    let second = ModelServer::serving(&[("second-a", "x")]).await;
    let mut keyed = first.provider("keyed", Api::Responses);
    keyed.preset = "openai".into();
    let mut config = config_with(vec![keyed, second.provider("second", Api::Chat)]);
    config.default_model = "unserved".into();
    let catalog = Catalog::default();
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        format!("keyed/{recommended}")
    );
    // Without its recommended model listed, the first model it lists.
    let plain = ModelServer::serving(&[("other", "x")]).await;
    config.providers[0].base_url = plain.base_url.clone();
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        "keyed/other"
    );
    // A provider waiting for its key or sign-in is passed over.
    config.providers[0].credential =
        Credential::Env("RIVER_PILOT_TEST_KEY_THAT_IS_NEVER_SET".into());
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        "second/second-a"
    );
    // A default naming it stays: its turns say what it waits for.
    config.default_model = "keyed/other".into();
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        "keyed/other"
    );
    config.default_model = "unserved".into();
    config.providers[0].credential = Credential::Session("nobody".into());
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        "second/second-a"
    );
    // One that could not be listed might serve the default: it stays.
    let denied = ModelServer::start(
        "401 Unauthorized",
        "Content-Type: application/json\r\n",
        r#"{"error":{"message":"denied"}}"#,
    )
    .await;
    config.providers[0] = Provider::new(
        "denied",
        Api::Chat,
        denied.base_url.clone(),
        Credential::Token("k".into()),
    );
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        "unserved"
    );
}

#[tokio::test]
async fn the_connection_check_probes_the_default_new_threads_take() {
    let refusal = Arc::new(Mutex::new(None));
    let server = ModelServer::serving_or(&[("hosted-a", "x")], refusal.clone()).await;
    let config = config_with(vec![server.provider("hosted", Api::Responses)]);
    let (_root, core) = core_with(config, None);
    let ready = check_connection(&core).await.unwrap();
    assert_eq!(ready["provider"], "hosted");
    assert_eq!(ready["model"], "hosted/hosted-a");
    // The provider listing and the default resolve to the same model.
    let probed: Vec<String> = server
        .posts()
        .iter()
        .map(|(_, body)| body["model"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(probed, ["hosted-a"]);
    // A failure lets every check finish. The provider still sees just one
    // more probe, including when the default is cached from the last check.
    *refusal.lock() = Some(answer(
        "403 Forbidden",
        "",
        &json!({"error": {
            "code": "not_allowed", "retryable": false
        }}),
    ));
    check_connection(&core).await.unwrap_err();
    assert_eq!(server.posts().len(), 2);
}

#[tokio::test]
async fn the_default_after_first_run_is_the_first_run_service_s_while_signed_in_to_it() {
    let all = Coexisting::new(true).await;
    let recommended = crate::provider::preset(&all.hosted.preset.id)
        .map(|preset| preset.recommended_model.clone())
        .unwrap();
    assert!(!recommended.is_empty());
    // The service lists its recommended model beside a deployment's handle.
    {
        let mut service = all.hosted.service.lock();
        let data = service.listing["data"].as_array_mut().unwrap();
        data.insert(
            0,
            json!({"id": "dep-6b6b20bd998f", "object": "model", "owned_by": "openai"}),
        );
        data.push(json!({"id": recommended, "object": "model", "owned_by": "open-weights"}));
    }
    let catalog = &all.core.state.catalog;
    let mut config = all.core.state.config.lock().clone();
    config.default_model = "unserved".into();
    // Signed in to the service first run offers, its recommended model
    // leads even with its providers listed last.
    config
        .providers
        .rotate_left(all.hosted.preset.providers.len());
    assert_eq!(config.providers[0].id, "openrouter");
    let hosted = all.hosted_model();
    let hosted = hosted.split('/').next().unwrap();
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        format!("{hosted}/{recommended}")
    );
    // Without its recommended model, another preset's, else what the
    // connection check answered on, else the first model listed, never the
    // handle.
    all.hosted.service.lock().listing["data"]
        .as_array_mut()
        .unwrap()
        .retain(|entry| entry["id"] != json!(recommended));
    let fresh = crate::app::models(&config, catalog, true).await.unwrap();
    assert!(fresh["models"].to_string().contains("dep-6b6b20bd998f"));
    let chatgpt = crate::provider::preset("chatgpt")
        .map(|preset| format!("chatgpt/{}", preset.recommended_model));
    let other = chatgpt.clone().unwrap_or_else(|| all.hosted_model());
    assert_eq!(catalog.served_default(&config, Asking::List).await, other);
    // Without the hosted service, the first configured provider's.
    config.providers.retain(|provider| {
        all.hosted
            .preset
            .providers
            .iter()
            .all(|hosted| hosted.id != provider.id)
    });
    let expected = chatgpt
        .as_deref()
        .unwrap_or("openrouter/vendor/routed-model");
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        expected
    );
}

#[tokio::test]
async fn an_older_build_s_claude_threads_run_on_the_first_run_service_once_it_lists_claude() {
    let root = tempfile::tempdir().unwrap();
    let hosted = crate::first_run_tests::stand().await;
    crate::first_run_tests::signed_in_as(&hosted, root.path(), &hosted.preset.sign_in).await;
    // New threads start on Claude Opus, as the older build's did, and the
    // first-run service's own pick is the same.
    let claude = Config::default().default_model;
    assert_eq!(claude, "claude-opus-5-5");
    assert_eq!(hosted.preset.recommended_model, claude);
    assert!(
        crate::provider::presets()
            .iter()
            .all(|preset| preset.recommended_model != "GLM-5.3"),
        "no preset starts threads on GLM"
    );
    hosted.service.lock().listing = json!({"object": "list", "data": [
        {"id": "aaa-first-listed", "object": "model", "owned_by": "open-weights"},
        {"id": "gpt-5.5", "object": "model", "owned_by": "openai"},
        {"id": "gemini-fixture", "object": "model", "owned_by": "gemini"},
    ]});
    let config = Config {
        providers: hosted.preset.providers.clone(),
        sign_ins: BTreeMap::from([(
            hosted.preset.sign_in.clone(),
            hosted.preset.oauth.clone().unwrap(),
        )]),
        ..Config::default()
    };
    let core = core_in(root.path(), config.clone(), None);
    let catalog = &core.state.catalog;
    let responses = hosted
        .preset
        .providers
        .iter()
        .find(|provider| provider.api == Api::Responses)
        .unwrap()
        .id
        .clone();
    // While the service lists no Claude, the model another preset picks
    // that it lists, not whatever it lists first.
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        format!("{responses}/gpt-5.5")
    );
    // Once it lists Claude as Anthropic's, Claude, named as the older
    // build named it.
    hosted.service.lock().listing["data"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": claude, "object": "model", "owned_by": "anthropic"}));
    crate::app::models(&config, catalog, true).await.unwrap();
    // On the next listing, with nothing saved and nothing done: a thread
    // created now, which never waits on a listing, takes Claude.
    assert_eq!(catalog.served_default(&config, Asking::Known).await, claude);
    assert_eq!(catalog.served_default(&config, Asking::List).await, claude);
    assert_eq!(config.default_model, claude);
    // A thread on the bare id goes to the service's Messages route, and
    // one on a Gemini model to its Interactions route, each with the
    // session's token.
    let messages = catalog.route(&config, &claude).await.unwrap();
    assert_eq!(messages.provider.api, Api::Messages);
    assert_eq!(messages.model, claude);
    let interactions = catalog.route(&config, "gemini-fixture").await.unwrap();
    assert_eq!(interactions.provider.api, Api::Interactions);
    let client = RoutedClient::new(core.clone());
    turn(&client, &claude).await.unwrap();
    turn(&client, "gemini-fixture").await.unwrap();
    {
        let service = hosted.service.lock();
        let path = |provider: &Provider, call: &str| {
            format!(
                "POST {}/{call}",
                reqwest::Url::parse(&provider.base_url).unwrap().path()
            )
        };
        let posts: Vec<&String> = service
            .hits
            .iter()
            .filter(|hit| hit.starts_with("POST ") && !hit.contains("/oauth/"))
            .collect();
        assert_eq!(
            posts,
            [
                &path(&messages.provider, "messages"),
                &path(&interactions.provider, "interactions"),
            ]
        );
        let hosted_bearer = format!(
            "Bearer {}",
            crate::first_run_tests::access_token_for("subject-a", 1)
        );
        let bearers: Vec<&str> = service
            .inference
            .iter()
            .map(|(bearer, _)| bearer.as_str())
            .collect();
        assert_eq!(bearers, [hosted_bearer.as_str(), hosted_bearer.as_str()]);
        assert!(
            service.inference_requests[0].contains(&format!("\"model\":\"{claude}\"")),
            "{}",
            service.inference_requests[0]
        );
    }

    // While the service rolls the Messages route out, a server from before
    // it answers 404 with no body: tried again, and once every try met one,
    // said to be a route not served yet.
    let policy = river_pilot_harness::RetryPolicy {
        attempts: 3,
        base_delay: Duration::from_millis(10),
        ..river_pilot_harness::RetryPolicy::default()
    };
    let session = core
        .state
        .catalog
        .accounts
        .get(&hosted.preset.sign_in)
        .unwrap();
    let client = river_pilot_harness::MessagesClient::new(messages.provider.endpoint(), policy)
        .unwrap()
        .with_dialect(messages.dialect.clone())
        .unwrap()
        .with_session(Some(session));
    let request = Request {
        model: claude.clone(),
        instructions: String::new(),
        input: vec![river_pilot_harness::Item::user_text("hi")],
        tools: Vec::new(),
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    async fn run(client: &river_pilot_harness::MessagesClient, request: &Request) -> Result<()> {
        let (sink, mut events) = mpsc::channel(64);
        let (result, ()) = tokio::join!(client.stream(request, sink), async {
            while events.recv().await.is_some() {}
        });
        result.map(|_| ())
    }
    hosted.service.lock().unserved = 1;
    run(&client, &request)
        .await
        .expect("the next try reaches a server with the route");
    hosted.service.lock().unserved = 3;
    let error = format!("{:#}", run(&client, &request).await.unwrap_err());
    assert!(error.contains("does not serve this route yet"), "{error}");
    assert!(error.contains("3 attempts"), "{error}");
}

#[tokio::test]
async fn only_a_curated_service_takes_another_preset_s_pick_over_the_checked_model() {
    let server = ModelServer::serving(&[("working-model", "x"), ("gpt-5.5", "x")]).await;
    // A gateway of one's own, set up from no preset, which lists another
    // preset's pick but may not serve it: the model its check answered on
    // stays the default.
    let mut config = config_with(vec![server.provider("gateway", Api::Responses)]);
    config.default_model = "unserved".into();
    let catalog = Catalog::default();
    *catalog.answered.lock() = Some("gateway/working-model".into());
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        "gateway/working-model"
    );
    // A service from a preset with a pick of its own, which lists others'
    // models beside it, takes another preset's pick before whatever its
    // check answered on.
    let mut curated = server.provider("curated", Api::Responses);
    curated.preset = "anthropic".into();
    config.providers = vec![curated];
    *catalog.answered.lock() = Some("curated/working-model".into());
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        "curated/gpt-5.5"
    );
}

#[tokio::test]
async fn the_default_falls_back_to_the_model_the_connection_check_answered_on() {
    let server = ModelServer::serving(&[
        ("dep-6b6b20bd998f", "x"),
        ("first-listed", "x"),
        ("answered", "x"),
    ])
    .await;
    let mut config = config_with(vec![server.provider("plain", Api::Responses)]);
    config.default_model = "unserved".into();
    let (_root, core) = core_with(config.clone(), None);
    let catalog = &core.state.catalog;
    // Never a deployment's handle: the first model listed.
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        "plain/first-listed"
    );
    // A model the check answered on wins over the first listed.
    *catalog.answered.lock() = Some("plain/answered".into());
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        "plain/answered"
    );
    // Not once its provider stops listing it.
    *catalog.answered.lock() = Some("gone/answered".into());
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        "plain/first-listed"
    );
    // The check records what it answered on, never a handle.
    let ready = check_connection(&core).await.unwrap();
    assert_ne!(ready["model"], "plain/dep-6b6b20bd998f");
    assert_eq!(
        *catalog.answered.lock(),
        ready["model"].as_str().map(str::to_owned)
    );
}

#[tokio::test]
async fn a_provider_that_never_lists_holds_up_neither_the_default_nor_the_check() {
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_url = format!("http://{}/v1", silent.local_addr().unwrap());
    let held = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            open.push(socket);
        }
    });
    let server = ModelServer::serving(&[]).await;
    let mut fixed = server.provider("fixed", Api::Responses);
    fixed.models.fixed = vec!["gpt-5.5".into()];
    // Added after the provider that serves the default, as a second
    // provider is: a model id goes to the first provider listing it, so
    // one ahead of it would be asked first.
    let mut config = config_with(vec![
        fixed,
        Provider::new("silent", Api::Chat, silent_url, Credential::None),
    ]);
    config.default_model = "gpt-5.5".into();
    let catalog = Catalog::default();
    let served = timeout(
        Duration::from_secs(5),
        catalog.served_default(&config, Asking::List),
    )
    .await
    .expect("a provider that lists the default answers for it");
    assert_eq!(served, "gpt-5.5");
    // Never asked, the silent one is unknown: the default stays, at once.
    config.default_model = "elsewhere".into();
    let known = timeout(
        Duration::from_secs(1),
        catalog.served_default(&config, Asking::Known),
    )
    .await
    .unwrap();
    assert_eq!(known, "elsewhere");
    config.default_model = "gpt-5.5".into();
    let (_root, core) = core_with(config, None);
    let ready = timeout(Duration::from_secs(10), check_connection(&core))
        .await
        .expect("the check finishes before the silent provider's listing times out")
        .unwrap();
    assert_eq!(ready["model"], "fixed/gpt-5.5");
    held.abort();
}

/// A provider that accepts connections and never answers, so anything that
/// lists it waits until its listing times out, and the task holding them.
async fn silent_provider(id: &str) -> anyhow::Result<(Provider, JoinHandle<()>)> {
    let silent = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", silent.local_addr()?);
    let held = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            open.push(socket);
        }
    });
    let provider = Provider::new(
        id,
        Api::Responses,
        url,
        Credential::Token(format!("{id}-key")),
    );
    Ok((provider, held))
}

/// Creates a thread in `cwd` on `model` through the workflow, as ⌘N does.
async fn create(core: &Core, cwd: &std::path::Path, model: &str) -> anyhow::Result<Value> {
    let id = uuid::Uuid::new_v4().to_string();
    let input = json!({"title": "New thread", "cwd": cwd.to_string_lossy(), "model": model});
    crate::workflow::execute(core, &id, "create", input, false).await
}

#[tokio::test]
async fn the_window_knows_which_defaults_are_saved_choices() -> Result<()> {
    let (root, core) = core_with(Config::default(), None);
    let path = root.path().join("config.toml");
    for (model, explicit) in [
        ("gpt-5.5", false),
        ("claude-opus-5-5", false),
        ("direct/gpt-5.5", true),
        ("custom", true),
    ] {
        let config = crate::config::patch_file(&path, json!({"defaultModel": model}))?;
        assert_eq!(
            config.for_window(&core.state)?["defaultModelExplicit"],
            explicit
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_linked_host_accepts_older_desktop_creates_with_or_without_a_model() -> Result<()> {
    let server = ModelServer::serving(&[("shared", "x")]).await;
    let mut config = config_with(vec![
        server.provider("gateway", Api::Chat),
        server.provider("direct", Api::Chat),
    ]);
    config.default_model = "gateway/shared".into();
    config.default_model_explicit = true;
    let (root, core) = core_with(config, None);
    for model in [None, Some("direct/shared")] {
        let mut input = json!({"title": "New thread", "cwd": root.path(), "humanCreated": true});
        if let Some(model) = model {
            input["model"] = json!(model);
        }
        let id = uuid::Uuid::new_v4().to_string();
        let thread = crate::workflow::execute(&core, &id, "create", input, false).await?;
        assert_eq!(thread["model"], model.unwrap_or("gateway/shared"));
    }
    Ok(())
}

#[test]
fn a_pin_requires_support_on_the_connection_used_to_create_or_import() {
    for operation in ["create", "import"] {
        let request = |input| crate::session::Request::Workflow {
            thread_id: "thread".into(),
            operation: operation.into(),
            input: Some(input),
        };
        let mut input = json!({"model": "direct/shared"});
        assert_eq!(request(input.clone()).requires(), None);
        input["pinnedProvider"] = json!(true);
        assert_eq!(
            request(input).requires(),
            Some(crate::link::wire::PINNED_PROVIDER)
        );
    }
}

#[tokio::test]
async fn a_pinned_reference_is_never_a_nickname_or_a_bare_id_at_another_provider() -> Result<()> {
    let server = ModelServer::serving(&[("direct/shared", "x"), ("shared-new", "x")]).await;
    let (root, core) = core_with(
        config_with(vec![server.provider("gateway", Api::Chat)]),
        None,
    );
    let input = json!({"title": "New thread", "cwd": root.path(), "humanCreated": true,
        "model": "direct/shared", "pinnedProvider": true});
    let id = uuid::Uuid::new_v4().to_string();
    let error = crate::workflow::execute(&core, &id, "create", input.clone(), false)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("direct"), "{error}");
    core.state
        .config
        .lock()
        .providers
        .push(server.provider("direct", Api::Chat));
    let thread = crate::workflow::execute(&core, &id, "create", input, false).await?;
    assert_eq!(thread["model"], "direct/shared");
    Ok(())
}

/// Whether creating a thread on `model` waits past a second: on the
/// listing a silent provider never finishes.
async fn create_waits(core: &Core, cwd: &std::path::Path, model: &str) -> bool {
    timeout(Duration::from_secs(1), create(core, cwd, model))
        .await
        .is_err()
}

/// Keeps a listing that named `references` in `root`, as an earlier start
/// whose providers answered would have: that start, for `next_start`.
async fn listed_earlier(root: &std::path::Path, config: &Config, references: &[&str]) -> Core {
    let core = core_in(root, config.clone(), None);
    let models: Vec<Value> = references
        .iter()
        .map(|reference| json!({"id": reference}))
        .collect();
    core.state.catalog.relist(config, &models, &[]).await;
    core
}

/// The next start over `root`, opened once `earlier` has let its store go
/// (`stop_all_tests::reopen_with`).
async fn next_start(
    earlier: Core,
    root: &std::path::Path,
    config: &Config,
) -> anyhow::Result<Core> {
    crate::stop_all_tests::reopen_with(earlier, || Ok(core_in(root, config.clone(), None))).await
}

/// The first create after a start used to list every provider before the
/// host confirmed the thread. Now a reference the last successful listing
/// named stands as given while nothing is listed yet, and the listing kept
/// for it is private and names no provider's address.
#[tokio::test]
async fn a_reference_the_last_listing_named_is_created_without_listing_after_a_start()
-> anyhow::Result<()> {
    let (silent, held) = silent_provider("silent").await?;
    let config = config_with(vec![silent.clone()]);
    let root = tempfile::tempdir()?;
    let earlier = listed_earlier(root.path(), &config, &["silent/model-x", "silent/model-y"]).await;
    let file = root.path().join(crate::saved_listing::FILE);
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&fs_err::metadata(&file)?.permissions()) & 0o777,
        0o600
    );
    let text = fs_err::read_to_string(&file)?;
    assert!(text.contains("\"silent/model-x\""));
    assert!(
        !text.contains(&silent.base_url) && !text.contains("127.0.0.1") && !text.contains("key"),
        "the listing kept names no address and no credential: {text}"
    );
    let core = next_start(earlier, root.path(), &config).await?;
    assert!(!core.state.catalog.listing_is_fresh(&config).await);
    let created = timeout(
        Duration::from_secs(1),
        create(&core, root.path(), "silent/model-x"),
    )
    .await
    .expect("a reference the last listing named waits on no listing")?;
    assert_eq!(created["model"], "silent/model-x");
    // A nickname still waits on the listing that resolves it.
    assert!(create_waits(&core, root.path(), "model").await);
    held.abort();
    Ok(())
}

/// A model saved while no provider listed, a nickname kept as typed, is no
/// proof: once a provider lists again, creating on it resolves it, however
/// many threads use it and whatever the last listing named.
#[tokio::test]
async fn a_nickname_saved_while_nothing_listed_resolves_once_a_provider_lists() -> anyhow::Result<()>
{
    let server = ModelServer::serving(&[("gpt-9-astra", "vendor")]).await;
    let config = config_with(vec![server.provider("local", Api::Chat)]);
    let root = tempfile::tempdir()?;
    let earlier = listed_earlier(root.path(), &config, &["local/gpt-9-astra"]).await;
    let core = next_start(earlier, root.path(), &config).await?;
    // A thread created on no model named, so nothing lists yet.
    let saved = crate::workflow::execute(
        &core,
        &uuid::Uuid::new_v4().to_string(),
        "create",
        json!({"title": "Saved", "cwd": root.path().to_string_lossy()}),
        false,
    )
    .await?;
    core.state.store.lock().conn.execute(
        "UPDATE threads SET body=json_set(body,'$.model','astra') WHERE id=?1",
        [saved["id"].as_str().unwrap()],
    )?;
    assert!(!core.state.catalog.listing_is_fresh(&config).await);
    let created = create(&core, root.path(), "astra").await?;
    assert_eq!(created["model"], "local/gpt-9-astra");
    assert!(server.listings() >= 1);
    Ok(())
}

/// A saved reference proves nothing once its provider's address or wire API
/// changed, or the provider is gone: it resolves through a listing.
#[tokio::test]
async fn a_saved_reference_proves_nothing_once_its_provider_changes_or_goes() -> anyhow::Result<()>
{
    let (silent, held) = silent_provider("silent").await?;
    let (moved, held_moved) = silent_provider("silent").await?;
    let (other, held_other) = silent_provider("other").await?;
    let root = tempfile::tempdir()?;
    let earlier = listed_earlier(
        root.path(),
        &config_with(vec![silent.clone()]),
        &["silent/model-x"],
    )
    .await;
    let core = next_start(earlier, root.path(), &config_with(vec![moved])).await?;
    assert!(create_waits(&core, root.path(), "silent/model-x").await);
    let mut chat = silent.clone();
    chat.api = Api::Chat;
    let core = next_start(core, root.path(), &config_with(vec![chat])).await?;
    assert!(create_waits(&core, root.path(), "silent/model-x").await);
    let core = next_start(core, root.path(), &config_with(vec![other])).await?;
    assert!(create_waits(&core, root.path(), "silent/model-x").await);
    for task in [held, held_moved, held_other] {
        task.abort();
    }
    Ok(())
}

/// The default model gets no exemption: it stands as given only when the
/// last listing named it.
#[tokio::test]
async fn the_default_model_stands_as_given_only_when_the_last_listing_named_it()
-> anyhow::Result<()> {
    let (silent, held) = silent_provider("silent").await?;
    let mut config = config_with(vec![silent]);
    config.default_model = "silent/default-x".into();
    let root = tempfile::tempdir()?;
    let core = core_in(root.path(), config.clone(), None);
    assert!(create_waits(&core, root.path(), "silent/default-x").await);
    // A start whose providers listed it.
    let core = next_start(core, root.path(), &config).await?;
    core.state
        .catalog
        .relist(&config, &[json!({"id": "silent/default-x"})], &[])
        .await;
    let core = next_start(core, root.path(), &config).await?;
    let created = timeout(
        Duration::from_secs(1),
        create(&core, root.path(), "silent/default-x"),
    )
    .await
    .expect("a default the last listing named waits on no listing")?;
    assert_eq!(created["model"], "silent/default-x");
    held.abort();
    Ok(())
}

/// A kept listing that is corrupt, of a newer format, or readable by others
/// proves nothing: every create resolves as it would without one.
#[tokio::test]
async fn a_corrupt_newer_or_shared_saved_listing_proves_nothing() -> anyhow::Result<()> {
    let (silent, held) = silent_provider("silent").await?;
    let config = config_with(vec![silent]);
    let root = tempfile::tempdir()?;
    let mut core = listed_earlier(root.path(), &config, &["silent/model-x"]).await;
    let file = root.path().join(crate::saved_listing::FILE);
    let valid: Value = serde_json::from_str(&fs_err::read_to_string(&file)?)?;
    let mut newer = valid.clone();
    newer["version"] = json!(2);
    for (contents, mode) in [
        (b"{not json".to_vec(), 0o600),
        (serde_json::to_vec(&newer)?, 0o600),
        (serde_json::to_vec(&valid)?, 0o644),
    ] {
        fs_err::write(&file, contents)?;
        fs_err::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(mode))?;
        core = next_start(core, root.path(), &config).await?;
        assert!(create_waits(&core, root.path(), "silent/model-x").await);
    }
    held.abort();
    Ok(())
}

/// Creates a thread in `cwd` as a person does who names no model.
async fn create_on_default(core: &Core, cwd: &std::path::Path) -> anyhow::Result<Value> {
    let id = uuid::Uuid::new_v4().to_string();
    let input = json!({"title": "New thread", "cwd": cwd, "humanCreated": true});
    let created = crate::workflow::execute(core, &id, "create", input, false).await?;
    Ok(created["model"].clone())
}

/// A host whose only provider hung as it started is on that provider's model
/// once it answers: the listing that failed does not stand for one that found
/// nobody to serve the default. New threads made meanwhile share one more,
/// and start as before if it takes longer than `HANGING_WAIT`.
#[tokio::test]
async fn a_failed_listing_does_not_settle_the_default() -> anyhow::Result<()> {
    let (open, gate) = tokio::sync::watch::channel(false);
    let (gated, asked, held) = gated_provider("gated", &["model-x"], gate).await?;
    let config = config_with(vec![gated]);
    let (root, core) = core_with(config.clone(), None);
    let catalog = &core.state.catalog;
    let requests = || asked.load(std::sync::atomic::Ordering::SeqCst);
    let (over, end) = tokio::sync::oneshot::channel::<()>();
    let end = futures_util::FutureExt::boxed(async move { drop(end.await) });
    let budget = Deadline::Signal(futures_util::FutureExt::shared(end));
    let start = crate::app::list_models_until(&config, catalog, ListMode::Cached, budget);
    let ends = async {
        eventually("the provider is asked", || requests() == 1).await;
        over.send(()).unwrap();
    };
    let (start, ()) = tokio::join!(start, ends);
    assert_eq!(start?["errors"][0]["provider"], "gated");
    // While it still hangs, a new thread starts without it after a while,
    // though the listing that failed gets too old to count meanwhile.
    let hangs = async {
        eventually("the provider is asked again", || requests() == 2).await;
        catalog.listed.lock().as_mut().unwrap().loaded -= LISTING_TTL;
        tokio::time::pause();
        tokio::time::Instant::now()
    };
    let (model, since) = tokio::join!(create_on_default(&core, root.path()), hangs);
    let waited = since.elapsed();
    tokio::time::resume();
    catalog.listed.lock().as_mut().unwrap().loaded += LISTING_TTL;
    assert_eq!(model?, config.default_model);
    assert!(waited <= HANGING_WAIT, "{waited:?}");
    let answers = async {
        eventually("all wait for one listing", || {
            catalog.joined.load(std::sync::atomic::Ordering::SeqCst) == 2
        })
        .await;
        open.send_replace(true);
    };
    let create = || create_on_default(&core, root.path());
    let (one, another, ()) = tokio::join!(create(), create(), answers);
    assert_eq!([one?, another?], ["gated/model-x", "gated/model-x"]);
    assert_eq!(create().await?, "gated/model-x");
    assert_eq!(requests(), 2);
    held.abort();
    Ok(())
}

/// A provider that is down is not asked again for each new thread where
/// another serves one to start on, or somebody chose the default.
#[tokio::test]
async fn a_failed_provider_is_not_asked_again_for_a_settled_default() -> anyhow::Result<()> {
    let built_in = Config::default().default_model;
    for (chosen, served) in [
        (None, "quick-1"),
        (None, &built_in),
        (Some("other"), "quick-1"),
    ] {
        let (down, asked, held) = failing_after("down", Duration::ZERO).await?;
        let quick = ModelServer::serving(&[(served, "vendor")]).await;
        let mut config = config_with(vec![down, quick.provider("quick", Api::Responses)]);
        if let Some(chosen) = chosen {
            config.default_model = chosen.to_owned();
            config.default_model_explicit = true;
        }
        let expected = chosen.map_or_else(|| format!("quick/{served}"), str::to_owned);
        let (root, core) = core_with(config, None);
        for _ in 0..3 {
            assert_eq!(create_on_default(&core, root.path()).await?, expected);
        }
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
        held.abort();
    }
    Ok(())
}

/// Nor is it asked twice for one new thread, or one sign-in, which looks for
/// the default it finds chosen and for the one it would leave.
#[tokio::test]
async fn a_failed_provider_is_asked_once_at_a_time() -> anyhow::Result<()> {
    let (down, asked, held) = failing_after("down", Duration::ZERO).await?;
    let mut config = config_with(vec![down]);
    let (root, core) = core_with(config.clone(), None);
    let catalog = &core.state.catalog;
    let requests = || asked.load(std::sync::atomic::Ordering::SeqCst);
    create_on_default(&core, root.path()).await?;
    assert_eq!(requests(), 1);
    let too_old = || catalog.listed.lock().as_mut().unwrap().loaded -= LISTING_TTL;
    too_old();
    create_on_default(&core, root.path()).await?;
    assert_eq!(requests(), 2);
    too_old();
    config.default_model = "chosen".into();
    config.default_model_explicit = true;
    assert_eq!(catalog.without(&config, "theirs").await, (None, true));
    assert_eq!(requests(), 3);
    held.abort();
    Ok(())
}

/// Nor is one asked again that answered and has no model to start on.
#[tokio::test]
async fn a_default_nobody_serves_is_looked_for_once() -> anyhow::Result<()> {
    let server = ModelServer::serving(&[("text-embedding-3-small", "vendor")]).await;
    let config = config_with(vec![server.provider("local", Api::Responses)]);
    let (root, core) = core_with(config.clone(), None);
    for _ in 0..3 {
        let model = create_on_default(&core, root.path()).await?;
        assert_eq!(model, config.default_model);
    }
    let listings = &core.state.catalog.flight_ids;
    assert_eq!(listings.load(std::sync::atomic::Ordering::SeqCst), 1);
    Ok(())
}

/// A create that takes a saved reference starts one background listing;
/// more such creates never stack another while it runs.
#[tokio::test]
async fn creates_on_saved_references_start_one_background_listing() -> anyhow::Result<()> {
    let (silent, held) = silent_provider("silent").await?;
    let config = config_with(vec![silent]);
    let root = tempfile::tempdir()?;
    let earlier = listed_earlier(root.path(), &config, &["silent/model-x"]).await;
    let core = next_start(earlier, root.path(), &config).await?;
    for _ in 0..3 {
        timeout(
            Duration::from_secs(1),
            create(&core, root.path(), "silent/model-x"),
        )
        .await
        .expect("a saved reference waits on no listing")?;
    }
    assert_eq!(core.state.catalog.flights.lock().len(), 1);
    assert!(
        !core.state.catalog.refresh_listing(&config),
        "a background listing is running already"
    );
    held.abort();
    Ok(())
}

#[tokio::test]
async fn every_provider_listing_the_default_is_checked_when_the_one_it_routes_to_refuses() {
    let refusal: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(Some(answer(
        "401 Unauthorized",
        "",
        &json!({"error": {"message": "refused"}}),
    ))));
    let refusing = ModelServer::serving_or(&[("gpt-5.5", "x")], refusal).await;
    let working = ModelServer::serving(&[("gpt-5.5", "x")]).await;
    let mut config = config_with(vec![
        refusing.provider("refusing", Api::Responses),
        working.provider("working", Api::Responses),
    ]);
    config.default_model = "gpt-5.5".into();
    let (_root, core) = core_with(config, None);
    let ready = check_connection(&core).await.unwrap();
    assert_eq!(ready["provider"], "working", "{ready}");
    assert_eq!(ready["model"], "working/gpt-5.5");
}

#[tokio::test]
async fn a_silent_provider_never_holds_up_one_that_answers_beside_an_unserved_default() {
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_url = format!("http://{}/v1", silent.local_addr().unwrap());
    let held = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            open.push(socket);
        }
    });
    let good = ModelServer::serving(&[("gpt-5.5", "x")]).await;
    let mut config = config_with(vec![
        good.provider("good", Api::Responses),
        Provider::new("silent", Api::Chat, silent_url, Credential::None),
    ]);
    config.default_model = "good/unserved".into();
    let (_root, core) = core_with(config, None);
    let ready = timeout(Duration::from_secs(10), check_connection(&core))
        .await
        .expect("the check finishes before the silent provider's listing times out")
        .unwrap();
    assert_eq!(ready["model"], "good/gpt-5.5");
    assert!(!good.posts().is_empty());
    held.abort();
}

#[tokio::test]
async fn a_saved_deployment_handle_is_replaced_and_never_probed() {
    let server = ModelServer::serving(&[("dep-6b6b20bd998f", "x"), ("safe-model", "x")]).await;
    let mut config = config_with(vec![server.provider("hosted", Api::Responses)]);
    let catalog = Catalog::default();
    let (root, core) = core_with(config.clone(), None);
    for handle in ["hosted/dep-6b6b20bd998f", "dep-6b6b20bd998f"] {
        config.default_model = handle.into();
        assert_eq!(
            catalog.served_default(&config, Asking::List).await,
            "hosted/safe-model",
            "{handle}"
        );
        let mut saved = config.clone();
        saved.default_model_explicit = true;
        *core.state.config.lock() = saved;
        let thread = create(&core, root.path(), handle).await.unwrap();
        assert_eq!(thread["model"], "hosted/safe-model");
    }
    assert!(server.posts().is_empty());
    // With only the handle listed nothing replaces it, and the check
    // probes no handle.
    let only = ModelServer::serving(&[("dep-6b6b20bd998f", "x")]).await;
    let mut config = config_with(vec![only.provider("hosted", Api::Responses)]);
    config.default_model = "hosted/dep-6b6b20bd998f".into();
    let (_root, core) = core_with(config, None);
    let error = check_connection(&core).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("deployment handle"),
        "{error:#}"
    );
    assert!(only.posts().is_empty());
}

#[test]
fn a_refusal_card_says_the_service_s_words_and_offers_its_fix() {
    use river_pilot_harness::responses::{SHARING_REQUIRED, TERMS_REQUIRED};
    // A provider of the first-run preset, which offers data sharing, and one
    // on a key, whose preset offers none.
    let hosted = crate::first_run_tests::first_run().providers[0].clone();
    let account = hosted.account().expect("a signed-in provider").to_owned();
    let keyed = Provider::new(
        "keyed",
        Api::Responses,
        "https://keyed.example/v1",
        Credential::Token("k".into()),
    );

    // Access refused: the service's words and its page, else the card as
    // it was.
    let card = refusal_card(
        "Svc",
        &hosted,
        "not_allowed",
        " Not open to your account yet ",
        Some("https://svc.example/waitlist"),
    );
    assert_eq!(card.title, "Svc access needed");
    assert_eq!(
        card.text,
        "Not open to your account yet. When you have access, send the thread a message to retry."
    );
    assert_eq!(card.url.as_deref(), Some("https://svc.example/waitlist"));
    assert_eq!(card.url_label, None);
    assert_eq!((card.sharing, card.sign_in), (None, None));
    let card = refusal_card("Svc", &hosted, "not_allowed", "", None);
    assert_eq!(
        card.text,
        "Your Svc account may not use it yet. Ask its administrators for access, then send the thread a message to retry."
    );
    // Only an https page is linked.
    for page in [
        "http://svc.example/waitlist",
        "javascript:alert(1)",
        "waitlist",
    ] {
        assert_eq!(
            refusal_card("Svc", &hosted, "not_allowed", "No.", Some(page)).url,
            None
        );
    }

    // The account blocked, with the page its preset names to appeal on: the
    // card a refused renewal raises. Any other page is the service's own.
    let appeal = crate::provider::preset(&hosted.preset)
        .unwrap()
        .appeal_url
        .as_str();
    let card = refusal_card("Svc", &hosted, "blocked", "Matched rule 7", Some(appeal));
    assert_eq!(
        crate::errors::Notice {
            id: card.id.clone(),
            ..blocked_notice(&account, "Svc", appeal)
        },
        card
    );
    let page = "https://svc.example/help";
    let card = refusal_card("Svc", &hosted, "blocked", "No longer open", Some(page));
    assert_eq!(card.url.as_deref(), Some(page));
    assert_eq!(card.url_label, None);

    // Data not shared: the account's data sharing, where its preset offers
    // it.
    // Its own address, which a service may name, is no page to open.
    let card = refusal_card(
        "Svc",
        &hosted,
        SHARING_REQUIRED,
        "Free use requires sharing!",
        Some("https://svc.example/account/sharing"),
    );
    assert_eq!(card.url, None);
    assert_eq!(card.title, "Svc data sharing needed");
    assert_eq!(
        card.text,
        "Free use requires sharing! Review it here; once it is on, send the thread a message to retry."
    );
    assert_eq!(card.sharing.as_deref(), Some(account.as_str()));
    let card = refusal_card(
        "Keyed",
        &keyed,
        SHARING_REQUIRED,
        "",
        Some("https://keyed.example/sharing"),
    );
    assert_eq!(card.sharing, None);
    assert_eq!(card.url.as_deref(), Some("https://keyed.example/sharing"));
    assert_eq!(
        card.text,
        "Keyed requires data sharing for your account. Once it is on, send the thread a message to retry."
    );

    // Terms not accepted: signing in again, which shows them, and the
    // terms themselves as a link.
    let card = refusal_card(
        "Svc",
        &hosted,
        TERMS_REQUIRED,
        "Accept the new terms",
        Some("https://svc.example/terms"),
    );
    assert_eq!(card.title, "Svc terms to accept");
    assert_eq!(
        card.text,
        "Accept the new terms. Sign in to Svc again to accept them, then send the thread a message to retry."
    );
    assert_eq!(card.sign_in.as_deref(), Some(account.as_str()));
    assert_eq!(card.url.as_deref(), Some("https://svc.example/terms"));
    assert_eq!(card.url_label.as_deref(), Some("Read the terms"));
    assert_eq!(card.sharing, None);
    let shown = serde_json::to_value(&card).unwrap();
    assert_eq!(shown["signIn"], account.as_str());
    assert_eq!(shown["urlLabel"], "Read the terms");
    // When the service's own words already instruct signing in again, do
    // not repeat that clause.
    let card = refusal_card(
        "Svc",
        &hosted,
        TERMS_REQUIRED,
        "Svc's terms have changed. Sign in to Svc again to accept them and keep using it.",
        Some("https://svc.example/terms"),
    );
    assert_eq!(
        card.text,
        "Svc's terms have changed. Sign in to Svc again to accept them and keep using it. Then send the thread a message to retry."
    );
    assert_eq!(card.sign_in.as_deref(), Some(account.as_str()));

    let shown = serde_json::to_value(&card).unwrap();
    assert!(
        shown.get("openProviders").is_none(),
        "openProviders: {shown}"
    );
    let card = refusal_card("Keyed", &keyed, TERMS_REQUIRED, "", None);
    assert_eq!(card.sign_in, None);
    assert_eq!(card.url_label, None);
    assert_eq!(
        card.text,
        "Keyed asks you to accept its terms. Accept them, then send the thread a message to retry."
    );
    let shown = serde_json::to_value(&card).unwrap();
    for absent in ["url", "urlLabel", "sharing", "signIn"] {
        assert!(shown.get(absent).is_none(), "{absent}: {shown}");
    }
}

#[tokio::test]
async fn a_refused_first_message_keeps_its_local_title_and_offers_sharing() -> Result<()> {
    use crate::action::{Action, Actor, dispatch};
    use crate::stop_all_tests::{create, until};

    let all = Coexisting::new(false).await;
    let core = &all.core;
    all.hosted.service.lock().inference_answer = Some((
        403,
        Vec::new(),
        json!({"error": {"code": "trace_sharing_required", "retryable": false}}),
    ));
    let id = create(&mut core.state.store.lock(), "New thread")?;
    core.state
        .store
        .lock()
        .patch(json!({"id": id, "untitled": true, "model": all.hosted_model()}))?;
    let prompt = "Explain this project";
    dispatch(
        core,
        Actor::User,
        Action::Send {
            id: id.clone(),
            request: Some(uuid::Uuid::new_v4().to_string()),
            prompt: prompt.into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: Default::default(),
            page: None,
        },
    )
    .await?;
    until("first turn refused", || {
        Ok(!core.state.store.lock().thread(&id)?.status.busy())
    })
    .await?;
    assert_eq!(all.hosted.service.lock().inference.len(), 1);
    assert_eq!(
        core.state.store.lock().thread(&id)?.title,
        crate::model::title_from(prompt)
    );
    let page = core.state.store.lock().transcript_page(&id, None)?;
    let errors: Vec<_> = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "error")
        .map(|item| item["text"].as_str().unwrap())
        .collect();
    assert_eq!(errors, ["Review data sharing before you try again."]);
    let notices = core.state.notices.lock();
    assert!(
        notices.iter().any(
            |card| card.sharing.as_ref() == Some(&all.hosted.preset.sign_in)
                && card.url.is_none()
                && card.account.is_none()
        ),
        "{notices:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_refusal_a_signed_in_account_can_fix_offers_the_fix() {
    use river_pilot_harness::responses::{SHARING_REQUIRED, TERMS_REQUIRED};
    let all = Coexisting::new(false).await;
    let client = RoutedClient::new(all.core.clone());
    let refuse = |code: &str, message: &str, url: Option<&str>| {
        all.hosted.service.lock().inference_answer = Some((
            403,
            Vec::new(),
            json!({"error": {"code": code, "message": message, "url": url, "retryable": false}}),
        ));
    };
    refuse(SHARING_REQUIRED, "Sharing is required.", None);
    let error = turn(&client, &all.hosted_model()).await.unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "Review data sharing before you try again."
    );
    refuse(
        TERMS_REQUIRED,
        "New terms apply.",
        Some("https://terms.example/"),
    );
    let error = turn(&client, &all.hosted_model()).await.unwrap_err();
    assert_eq!(format!("{error:#}"), "New terms apply. (terms_required)");
    let account = all.hosted.preset.sign_in.as_str();
    let notices = all.core.state.notices.lock().clone();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert_eq!(notices[0].sharing.as_deref(), Some(account));
    assert!(notices[0].text.starts_with("Sharing is required. "));
    assert_eq!(notices[1].sign_in.as_deref(), Some(account));
    assert_eq!(notices[1].url.as_deref(), Some("https://terms.example/"));
    assert!(notices[1].text.starts_with("New terms apply. "));
    // Neither was retried.
    assert_eq!(all.hosted.service.lock().inference.len(), 2);
}

#[tokio::test]
async fn a_sharing_refusal_without_a_review_action_keeps_its_diagnostic() {
    let all = Coexisting::new(false).await;
    let client = RoutedClient::new(all.core.clone());
    *all.vendor("custom").refusal.lock() = Some(answer(
        "403 Forbidden",
        "",
        &json!({"error": {"code": SHARING_REQUIRED, "message": "Sharing is required.", "retryable": false}}),
    ));
    let error = turn(&client, "custom/custom-model").await.unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "Sharing is required. (sharing_required)"
    );
}

#[tokio::test]
async fn quota_and_capacity_exhaustion_raise_a_card_to_open_providers() {
    let all = Coexisting::new(false).await;
    let client = RoutedClient::new(all.core.clone());

    all.hosted.service.lock().inference_answer = Some((
        429,
        Vec::new(),
        json!({"error": {
            "code": "quota_exhausted",
            "type": "insufficient_quota",
            "message": "You've used this month's allowance. It renews on January 1.",
            "retryable": false,
        }}),
    ));
    let error = turn(&client, &all.hosted_model()).await.unwrap_err();
    assert!(matches!(
        error.downcast_ref::<RequestError>(),
        Some(RequestError::Terminal(_))
    ));

    all.hosted.service.lock().inference_answer = Some((
        503,
        Vec::new(),
        json!({"error": {
            "code": "capacity_exhausted",
            "message": "Capacity is used up for everyone this month. It renews on January 1; you can add your own provider in Settings meanwhile.",
            "retryable": false,
        }}),
    ));
    let error = turn(&client, &all.hosted_model()).await.unwrap_err();
    assert!(matches!(
        error.downcast_ref::<RequestError>(),
        Some(RequestError::Terminal(_))
    ));

    // A non-limit terminal error raises no Needs-you card.
    all.hosted.service.lock().inference_answer = Some((
        400,
        Vec::new(),
        json!({"error": {"code": "invalid_request", "message": "Bad input.", "retryable": false}}),
    ));
    turn(&client, &all.hosted_model()).await.unwrap_err();

    let notices = all.core.state.notices.lock().clone();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(notices[0].title.ends_with(" limit reached"), "{notices:?}");
    assert_eq!(
        notices[0].text,
        "You've used this month's allowance. It renews on January 1. You can add another provider in Settings → Providers meanwhile."
    );
    assert!(notices[0].open_providers);
    assert_eq!(
        serde_json::to_value(&notices[0]).unwrap()["openProviders"],
        true
    );

    assert!(
        notices[1].title.ends_with(" capacity reached"),
        "{notices:?}"
    );
    assert_eq!(
        notices[1].text,
        "Capacity is used up for everyone this month. It renews on January 1; you can add your own provider in Settings meanwhile."
    );
    assert!(notices[1].open_providers);

    // Capacity refusal whose message does not mention Settings still offers guidance.
    let card = limit_card(
        "Svc",
        "Unavailable.\n\nresponses: HTTP 503 Service Unavailable: {\"error\":{\"code\":\"capacity_exhausted\",\"message\":\"Unavailable for now.\",\"retryable\":false}}",
    )
    .expect("capacity card");
    assert_eq!(card.title, "Svc capacity reached");
    assert_eq!(
        card.text,
        "Unavailable for now. You can add another provider in Settings → Providers meanwhile."
    );
    assert!(card.open_providers);

    // Multi-paragraph `error.message` containing `{` still parses the trailing JSON.
    let card = limit_card(
        "Svc",
        "Allowance spent.\n\nSee {plan} details.\n\nresponses: HTTP 429 Too Many Requests: {\"error\":{\"code\":\"quota_exhausted\",\"message\":\"Allowance spent.\\n\\nSee {plan} details.\",\"retryable\":false}}",
    )
    .expect("multi-paragraph quota card");
    assert_eq!(card.title, "Svc limit reached");
    assert!(
        card.text
            .starts_with("Allowance spent.\n\nSee {plan} details.")
    );
    assert!(card.open_providers);

    // Direct vendor quota 429 without `retryable` / `\n\n` lead.
    let card = limit_card(
        "Vendor",
        "responses: HTTP 429 Too Many Requests: {\"error\":{\"type\":\"insufficient_quota\",\"message\":\"You exceeded your current quota.\"}}",
    )
    .expect("vendor quota card");
    assert_eq!(card.title, "Vendor limit reached");
    assert_eq!(
        card.text,
        "You exceeded your current quota. You can add another provider in Settings → Providers meanwhile."
    );

    // Empty `error.message` falls back to default copy for both quota and capacity.
    let quota_empty = limit_card(
        "Svc",
        "responses: HTTP 429 Too Many Requests: {\"error\":{\"code\":\"quota_exhausted\"}}",
    )
    .expect("empty quota card");
    assert_eq!(
        quota_empty.text,
        "Your Svc allowance is spent. You can add another provider in Settings → Providers meanwhile."
    );
    let cap_empty = limit_card(
        "Svc",
        "responses: HTTP 503 Service Unavailable: {\"error\":{\"type\":\"capacity_exhausted\"}}",
    )
    .expect("empty capacity card");
    assert_eq!(
        cap_empty.text,
        "Svc capacity is exhausted for now. You can add another provider in Settings → Providers meanwhile."
    );
}

#[tokio::test]
async fn an_account_whose_first_run_service_lists_one_model_starts_threads_on_it() {
    const ONLY: &str = "moonshotai/Kimi-K3.1-Pro";
    let root = tempfile::tempdir().unwrap();
    let hosted = crate::first_run_tests::stand().await;
    crate::first_run_tests::signed_in_as(&hosted, root.path(), &hosted.preset.sign_in).await;
    let responses = crate::first_run_tests::responses_provider(&hosted.preset);
    // Listed as the service lists the models it runs itself.
    let owner = responses
        .owner_dialects
        .iter()
        .find(|(_, dialect)| dialect.reasoning_text)
        .map(|(owner, _)| owner.clone())
        .expect("the service runs models of its own");
    hosted.service.lock().listing = json!({"object": "list", "data": [
        {"id": ONLY, "object": "model", "owned_by": owner},
    ]});
    // Neither the preset's own pick nor the default new threads start on is
    // that one.
    assert!(!hosted.preset.recommended_model.is_empty());
    assert_ne!(hosted.preset.recommended_model, ONLY);
    let config = Config {
        providers: hosted.preset.providers.clone(),
        sign_ins: BTreeMap::from([(
            hosted.preset.sign_in.clone(),
            hosted.preset.oauth.clone().unwrap(),
        )]),
        ..Config::default()
    };
    assert_ne!(config.default_model, ONLY);
    let core = core_in(root.path(), config.clone(), None);
    let catalog = &core.state.catalog;
    let expected = format!("{}/{ONLY}", responses.id);
    assert_eq!(
        catalog.recommended(&config, Asking::List).await.as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(
        catalog.served_default(&config, Asking::List).await,
        expected
    );
    // Once listed, without waiting on the service again.
    assert_eq!(
        catalog.served_default(&config, Asking::Known).await,
        expected
    );
}

/// The model ids a `models` answer lists.
fn ids(list: &Value) -> Vec<&str> {
    list["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["id"].as_str().unwrap())
        .collect()
}

fn seed_picker(catalog: &Catalog, provider: &Provider, age: Duration) {
    let slot = Arc::new(Slot::default());
    *slot.cached.write() = Some(CachedModels {
        loaded: Instant::now() - age,
        models: vec![ModelEntry {
            id: "old".into(),
            owned_by: Some("vendor".into()),
            ..ModelEntry::default()
        }],
    });
    let key = catalog.listing_key(provider);
    catalog.listings.lock().insert(key, slot);
}

#[tokio::test]
async fn a_picker_never_offers_a_model_that_resolves_to_its_sibling() -> Result<()> {
    let (open, gate) = tokio::sync::watch::channel(false);
    let (slow, asked, held) = gated_provider("slow", &["old"], gate).await?;
    let fast = ModelServer::serving(&[("old", "vendor"), ("ol", "vendor")]).await;
    let config = config_with(vec![fast.provider("fast", Api::Responses), slow]);
    let (root, core) = core_with(config.clone(), None);
    let catalog = &core.state.catalog;
    for provider in &config.providers {
        seed_picker(catalog, provider, Duration::from_secs(60));
    }
    crate::app::models(&config, catalog, false).await?;
    let thread = create(&core, root.path(), "slow/old").await?;
    let mut refresh = std::pin::pin!(crate::app::models(&config, catalog, true));
    assert!(futures_util::poll!(&mut refresh).is_pending());
    eventually("only the fast provider has answered", || {
        asked.load(Ordering::SeqCst) == 1
            && catalog.known_models(&config.providers[0]).unwrap().len() == 2
    })
    .await;
    let read = || crate::remote_control::models(&core);
    let before = timeout(Duration::from_secs(5), read()).await??;
    assert_eq!(ids(&before), ["fast/old", "slow/old"]);
    open.send_replace(true);
    refresh.await?;
    let after = read().await?;
    assert_eq!(ids(&after), ["fast/ol", "fast/old", "slow/old"]);
    let choice = ids(&after)[0];
    let result = crate::action::dispatch(
        &core,
        crate::action::Actor::User,
        crate::action::Action::SetModel {
            id: thread["id"].as_str().unwrap().into(),
            model: choice.into(),
            effort: String::new(),
            window: 0,
            context_window: None,
        },
    )
    .await?;
    assert_eq!(result["model"], choice);
    held.abort();
    Ok(())
}

#[tokio::test]
async fn an_expired_picker_gets_the_provider_answer_on_the_same_read() -> Result<()> {
    for (status, expected) in [("200 OK", "hosted/new"), ("403 Forbidden", "hosted/old")] {
        let server = ModelServer::start(status, "", r#"{"data":[{"id":"new"}]}"#).await;
        let provider = server.provider("hosted", Api::Responses);
        let config = config_with(vec![provider.clone()]);
        let catalog = Catalog::default();
        seed_picker(&catalog, &provider, LISTING_TTL);
        let list = crate::app::picker_models(&config, &catalog, false).await?;
        assert_eq!(ids(&list), [expected]);
        eventually("the listing finishes", || catalog.flights.lock().is_empty()).await;
        assert_eq!(server.requests.lock().len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn picker_rechecks_a_warm_owner_without_waiting_for_the_provider() -> Result<()> {
    use crate::{action::Actor, session::Request};
    let pair = crate::peers_tests::linked(&[crate::link::REFRESH_MODELS])?;
    let (open, gate) = tokio::sync::watch::channel(false);
    let (mut provider, requests, held) = gated_provider("hosted", &["old", "new"], gate).await?;
    provider.owner_dialects.entry("vendor".into()).or_default();
    pair.owner.state.config.lock().providers = vec![provider.clone()];
    let catalog = &pair.owner.state.catalog;
    seed_picker(catalog, &provider, PICKER_AGE);
    let ask = || {
        crate::session::handle(
            &pair.hub,
            Actor::User,
            Request::Backend {
                method: "models".into(),
                params: json!({"host": pair.host}),
            },
        )
    };
    let config = pair.owner.state.config.lock().clone();
    crate::app::models(&config, catalog, false).await?;
    let published = catalog.listed.lock().as_ref().unwrap().loaded;
    let limit = Duration::from_secs(5);
    // Neither the linked picker nor a phone reading during the check waits on the provider.
    assert_eq!(ids(&timeout(limit, ask()).await??), ["hosted/old"]);
    eventually("the owner rechecks its listing", || {
        requests.load(Ordering::SeqCst) == 1
    })
    .await;
    let phone = || crate::remote_control::models(&pair.owner);
    assert_eq!(ids(&timeout(limit, phone()).await??), ["hosted/old"]);
    // A turn that needs owner metadata still has a valid routing cache.
    let routed = timeout(limit, catalog.route(&config, "hosted/old")).await??;
    assert_eq!(routed.owned_by.as_deref(), Some("vendor"));
    // Serving stale rows must not give them a new routing lifetime.
    assert_eq!(catalog.listed.lock().as_ref().unwrap().loaded, published);
    open.send_replace(true);
    eventually("the check finishes", || catalog.flights.lock().is_empty()).await;
    assert!(catalog.listed_before(&config, "hosted/new"));
    assert_eq!(ids(&ask().await?), ["hosted/new", "hosted/old"]);
    assert_eq!(ids(&phone().await?), ["hosted/new", "hosted/old"]);
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    held.abort();
    Ok(())
}

/// A composer that keeps one service's terms current (`recheck_provider`)
/// asks that service alone, at most once a minute however many turns run.
#[tokio::test]
async fn a_provider_is_rechecked_alone_and_at_most_once_a_minute() -> Result<()> {
    use crate::{action::Actor, session::Request};
    let hosted = ModelServer::serving(&[("old", "vendor"), ("new", "vendor")]).await;
    let other = ModelServer::serving(&[("old", "vendor")]).await;
    let config = config_with(vec![
        hosted.provider("hosted", Api::Responses),
        other.provider("other", Api::Responses),
    ]);
    let (_root, core) = core_with(config.clone(), None);
    let catalog = &core.state.catalog;
    // Both are due for another look.
    for provider in &config.providers {
        seed_picker(catalog, provider, PICKER_AGE);
    }
    crate::app::models(&config, catalog, false).await?;
    let recheck = || {
        crate::session::handle(
            &core,
            Actor::User,
            Request::Backend {
                method: "models".into(),
                params: json!({"provider": "hosted"}),
            },
        )
    };
    // Two quick turns, each asking as it starts and as it ends.
    for _ in 0..4 {
        assert_eq!(ids(&recheck().await?), ["hosted/new", "hosted/old"]);
    }
    assert_eq!(hosted.requests.lock().len(), 1);
    // The whole list has what it learned, and nobody else was asked.
    assert_eq!(
        ids(&crate::app::models(&config, catalog, false).await?),
        ["hosted/new", "hosted/old", "other/old"]
    );
    assert_eq!(hosted.requests.lock().len(), 1);
    assert!(other.requests.lock().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_cold_provider_answering_beside_a_warm_one_is_remembered() -> Result<()> {
    let first = ModelServer::serving(&[("old", "vendor")]).await;
    let second = ModelServer::serving(&[("new", "vendor")]).await;
    let config = config_with(vec![
        first.provider("one", Api::Responses),
        second.provider("two", Api::Responses),
    ]);
    let root = tempfile::tempdir()?;
    let core = core_in(root.path(), config.clone(), None);
    let catalog = &core.state.catalog;
    catalog.models(&config.providers[0], false).await?;
    catalog
        .relist(&config, &[json!({"id":"one/old"})], &["two"])
        .await;
    assert_eq!(
        ids(&crate::remote_control::models(&core).await?),
        ["one/old", "two/new"]
    );
    eventually("the combined list is saved", || {
        catalog.listed_before(&config, "two/new")
    })
    .await;
    assert_eq!(first.requests.lock().len(), 1);
    assert_eq!(second.requests.lock().len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_empty_background_check_does_not_answer_a_manual_refresh() -> Result<()> {
    let (open, gate) = tokio::sync::watch::channel(false);
    let (provider, requests, held) = gated_provider("hosted", &[], gate).await?;
    let config = config_with(vec![provider.clone()]);
    let catalog = Catalog::default();
    seed_picker(&catalog, &provider, PICKER_AGE);
    catalog.recheck_picker(&config);
    eventually("the check reaches the provider", || {
        requests.load(Ordering::SeqCst) == 1
    })
    .await;
    let mut refresh = std::pin::pin!(catalog.models(&provider, true));
    assert!(futures_util::poll!(&mut refresh).is_pending());
    open.send_replace(true);
    assert!(refresh.await?.is_empty());
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    held.abort();
    Ok(())
}

#[tokio::test]
async fn picker_keeps_the_last_listing_and_backs_off_on_a_failed_or_empty_check() -> Result<()> {
    for status in ["403 Forbidden", "200 OK"] {
        let server = ModelServer::start(status, "", r#"{"data":[]}"#).await;
        let provider = server.provider("hosted", Api::Responses);
        let config = config_with(vec![provider.clone()]);
        let root = tempfile::tempdir()?;
        let core = core_in(root.path(), config.clone(), None);
        let catalog = &core.state.catalog;
        seed_picker(catalog, &provider, PICKER_AGE);
        // Routing, unlike a picker read, still considers this listing fresh.
        assert_eq!(
            ids(&crate::app::models(&config, catalog, false).await?),
            ["hosted/old"]
        );
        assert!(server.requests.lock().is_empty());
        for _ in 0..2 {
            assert_eq!(
                ids(&crate::remote_control::models(&core).await?),
                ["hosted/old"]
            );
            eventually("the check finishes", || catalog.flights.lock().is_empty()).await;
            assert_eq!(server.requests.lock().len(), 1);
            assert!(catalog.listed_before(&config, "hosted/old"));
        }
    }
    Ok(())
}

/// A window asks its own daemon about a linked host's models
/// (`link::HOST_MODELS`): the list and whether a model is served are that
/// host's, from its own providers, so a thread there is never offered the
/// window's ChatGPT models, and one set to them reads as not served there.
#[tokio::test]
async fn a_linked_host_s_models_and_availability_are_its_own() -> anyhow::Result<()> {
    use crate::{action::Actor, session::Request};
    let mac = ModelServer::serving(&[("gpt-6.2-astra", "openai")]).await;
    let vm = ModelServer::serving(&[("hosted-model", "x")]).await;
    let pair = crate::peers_tests::linked(&[
        crate::link::REFRESH_MODELS,
        crate::link::MODEL_AVAILABILITY,
    ])?;
    pair.hub.state.config.lock().providers = vec![mac.provider("chatgpt", Api::Responses)];
    {
        let mut config = pair.owner.state.config.lock();
        config.providers = vec![
            vm.provider("hosted", Api::Responses),
            vm.provider("hosted-messages", Api::Messages),
        ];
        config.default_model = "hosted/hosted-model".into();
    }
    let hub_host = pair.hub.state.host.clone();
    let ask = |method: &str, params: Value| {
        crate::session::handle(
            &pair.hub,
            Actor::User,
            Request::Backend {
                method: method.into(),
                params,
            },
        )
    };
    // Its own models, named or not.
    for params in [json!({}), json!({"host": hub_host}), json!({"host": ""})] {
        let own = ask("models", params.clone()).await?;
        assert_eq!(ids(&own), ["chatgpt/gpt-6.2-astra"], "{params}");
        assert_eq!(own["providers"], json!(["chatgpt"]), "{params}");
    }
    // The linked host's, refreshed or not.
    for params in [
        json!({"host": pair.host}),
        json!({"host": pair.host, "refresh": true}),
    ] {
        let theirs = ask("models", params.clone()).await?;
        assert_eq!(
            ids(&theirs),
            ["hosted-messages/hosted-model", "hosted/hosted-model"],
            "{params}"
        );
        assert_eq!(theirs["providers"], json!(["hosted", "hosted-messages"]));
    }
    // The window's ChatGPT model is served here, and not there.
    assert_eq!(
        ask(
            "model_availability",
            json!({"model": "chatgpt/gpt-6.2-astra"})
        )
        .await?,
        json!({"available": true})
    );
    let here = crate::remote_control::computer_name();
    assert_eq!(
        ask(
            "model_availability",
            json!({"model": "chatgpt/gpt-6.2-astra", "host": pair.host}),
        )
        .await?,
        json!({
            "available": false,
            "reason": format!("No provider \"chatgpt\" is configured on {here}."),
            "waiting": [],
            "default": "hosted/hosted-model",
        })
    );
    // A host from before availability is not asked: the call says why.
    pair.link
        .capabilities
        .lock()
        .retain(|capability| *capability != crate::link::MODEL_AVAILABILITY);
    let error = ask(
        "model_availability",
        json!({"model": "chatgpt/gpt-6.2-astra", "host": pair.host}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("from before model_availability"),
        "{error:#}"
    );
    // A host this daemon is not linked to is a link error, never this
    // daemon's own answer.
    let error = ask("models", json!({"host": "elsewhere"}))
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").starts_with(crate::link::LINK_ERROR),
        "{error:#}"
    );
    Ok(())
}

/// A linked host reports its own sign-ins and settings over its link; the
/// daemon tells its windows that what that host serves may have changed
/// (`peers::HOST_MODELS_CHANGED`), naming the host and nothing else, so a
/// window asks that host again without waiting for its own cache to age.
#[tokio::test]
async fn a_linked_host_s_sign_ins_and_settings_tell_windows_to_ask_it_again() -> anyhow::Result<()>
{
    #[derive(Default)]
    struct Recorded(std::sync::Mutex<Vec<(String, Value)>>);
    impl Events for Recorded {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().unwrap().push((name.to_owned(), payload));
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let events = Arc::new(Recorded::default());
    let core = crate::session_tests::core_with(root.path(), events.clone())?;
    for (event, payload) in [
        ("river-pilot-sign-in", json!({"account": "hosted"})),
        ("river-pilot-chatgpt", Value::Null),
        (
            "river-pilot-config",
            json!({"providers": [], "secret": "never sent on"}),
        ),
    ] {
        crate::peers::receive(&core, "vm-host", event, &payload)?;
    }
    let told: Vec<Value> = events
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|(name, _)| name == crate::peers::HOST_MODELS_CHANGED)
        .map(|(_, payload)| payload.clone())
        .collect();
    assert_eq!(told, vec![json!({"host": "vm-host"}); 3]);
    Ok(())
}

/// A linked host's model list is waited for past the host's own listing
/// budget, by the link's margin, so a provider stalled there costs only its
/// own models; every other call to a host keeps the default deadline.
#[test]
fn a_linked_host_s_model_list_is_waited_for_past_its_listing_budget() {
    use crate::session::Request;
    let call = |method: &str| Request::Backend {
        method: method.into(),
        params: json!({"refresh": true}),
    };
    assert_eq!(
        call("models").peer_timeout(),
        Some(LISTING_TIMEOUT + Duration::from_secs(15))
    );
    assert!(call("models").peer_timeout() > Some(LISTING_TIMEOUT));
    for method in ["model_route", "model_availability", "process_memory"] {
        assert_eq!(
            call(method).peer_timeout(),
            Some(Duration::from_secs(30)),
            "{method}"
        );
    }
}

/// A provider whose listing names `models`, each owned by `vendor`, only once
/// `gate` opens, counting the listings it is asked for.
async fn gated_provider(
    id: &str,
    models: &[&str],
    gate: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<(
    Provider,
    Arc<std::sync::atomic::AtomicUsize>,
    JoinHandle<()>,
)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let listing = json!({"data": models
        .iter()
        .map(|id| json!({"id": id, "owned_by": "vendor"}))
        .collect::<Vec<_>>()})
    .to_string();
    let counted = asked.clone();
    let task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let counted = counted.clone();
            let listing = listing.clone();
            let mut gate = gate.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|part| part == b"\r\n\r\n") {
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(count) => request.extend_from_slice(&buffer[..count]),
                    }
                }
                if !request.starts_with(b"GET ") {
                    return;
                }
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if gate.wait_for(|open| *open).await.is_err() {
                    return;
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{listing}",
                    listing.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    let provider = Provider::new(
        id,
        Api::Responses,
        url,
        Credential::Token(format!("{id}-key")),
    );
    Ok((provider, asked, task))
}

/// Waits until `done` holds, polling: what is awaited is the state of tasks
/// this test started.
async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    timeout(Duration::from_secs(20), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

/// The listing at a start, a model list a window asks for, and the listing a
/// create on a saved reference starts, asked together, make one listing,
/// and each gets what it listed.
#[tokio::test]
async fn a_start_a_model_list_and_a_create_asked_together_share_one_listing() -> anyhow::Result<()>
{
    let (open, gate) = tokio::sync::watch::channel(false);
    let (gated, asked, held) = gated_provider("gated", &["model-x", "model-new"], gate).await?;
    let config = config_with(vec![gated]);
    let root = tempfile::tempdir()?;
    let earlier = listed_earlier(root.path(), &config, &["gated/model-x"]).await;
    let core = next_start(earlier, root.path(), &config).await?;
    let start = {
        let (config, state) = (config.clone(), core.state.clone());
        tokio::spawn(async move { crate::app::models(&config, &state.catalog, false).await })
    };
    eventually("the start's listing asks the provider", || {
        asked.load(std::sync::atomic::Ordering::SeqCst) == 1
    })
    .await;
    let window = {
        let (config, state) = (config.clone(), core.state.clone());
        tokio::spawn(async move { crate::app::models(&config, &state.catalog, false).await })
    };
    let created = timeout(
        Duration::from_secs(1),
        create(&core, root.path(), "gated/model-x"),
    )
    .await
    .expect("a saved reference waits on no listing")?;
    assert_eq!(created["model"], "gated/model-x");
    eventually(
        "the window's list and the create's listing join the start's",
        || {
            core.state
                .catalog
                .joined
                .load(std::sync::atomic::Ordering::SeqCst)
                == 2
        },
    )
    .await;
    open.send_replace(true);
    let start = start.await??;
    let window = window.await??;
    assert_eq!(start, window);
    assert!(start.to_string().contains("gated/model-new"));
    eventually("the listing ends", || {
        core.state.catalog.flights.lock().is_empty()
    })
    .await;
    assert!(core.state.catalog.listing_is_fresh(&config).await);
    assert!(core.state.catalog.listed_before(&config, "gated/model-new"));
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
    held.abort();
    Ok(())
}

/// While a listing waits on one provider after another failed, a create on
/// a saved reference joins it: the failed provider is not asked again.
#[tokio::test]
async fn a_create_during_a_listing_asks_no_failed_provider_again() -> anyhow::Result<()> {
    let failing = ModelServer::start("401 Unauthorized", "", "{}").await;
    let (open, gate) = tokio::sync::watch::channel(false);
    let (gated, asked, held) = gated_provider("gated", &["model-x"], gate).await?;
    let config = config_with(vec![failing.provider("failing", Api::Responses), gated]);
    let root = tempfile::tempdir()?;
    let earlier = listed_earlier(root.path(), &config, &["gated/model-x"]).await;
    let core = next_start(earlier, root.path(), &config).await?;
    let start = {
        let (config, state) = (config.clone(), core.state.clone());
        tokio::spawn(async move { crate::app::models(&config, &state.catalog, false).await })
    };
    eventually("the start asks both providers", || {
        asked.load(std::sync::atomic::Ordering::SeqCst) == 1 && failing.listings() >= 1
    })
    .await;
    let failed = failing.listings();
    timeout(
        Duration::from_secs(1),
        create(&core, root.path(), "gated/model-x"),
    )
    .await
    .expect("a saved reference waits on no listing")?;
    eventually("the create's listing joins the start's", || {
        core.state
            .catalog
            .joined
            .load(std::sync::atomic::Ordering::SeqCst)
            == 1
    })
    .await;
    open.send_replace(true);
    start.await??;
    eventually("the listing ends", || {
        core.state.catalog.flights.lock().is_empty()
    })
    .await;
    assert_eq!(
        failing.listings(),
        failed,
        "the failed provider was asked again"
    );
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
    held.abort();
    Ok(())
}

/// A provider whose listing, `delay` after each request, refuses it as
/// unauthorized (which is never retried), counting the listings it is asked.
async fn failing_after(
    id: &str,
    delay: Duration,
) -> anyhow::Result<(
    Provider,
    Arc<std::sync::atomic::AtomicUsize>,
    JoinHandle<()>,
)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = asked.clone();
    let task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let counted = counted.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|part| part == b"\r\n\r\n") {
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(count) => request.extend_from_slice(&buffer[..count]),
                    }
                }
                if !request.starts_with(b"GET ") {
                    return;
                }
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(delay).await;
                let body = r#"{"error":{"message":"no"}}"#;
                let response = format!(
                    "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    let provider = Provider::new(
        id,
        Api::Responses,
        url,
        Credential::Token(format!("{id}-key")),
    );
    Ok((provider, asked, task))
}

/// A fresh model list asked while a slow listing runs is not queued behind
/// it, and listings asked in a loop beside it cannot starve it: it lists at
/// once, sharing the slow provider's request rather than asking it again.
#[tokio::test]
async fn a_fresh_list_is_neither_queued_behind_a_slow_listing_nor_starved() -> anyhow::Result<()> {
    let (open, gate) = tokio::sync::watch::channel(false);
    let (slow, asked, held) = gated_provider("slow", &["model-x"], gate).await?;
    let quick = ModelServer::serving(&[("quick-1", "vendor")]).await;
    let config = config_with(vec![slow, quick.provider("quick", Api::Responses)]);
    let (_root, core) = core_with(config.clone(), None);
    let slow_listing = {
        let (config, state) = (config.clone(), core.state.clone());
        tokio::spawn(async move { crate::app::models(&config, &state.catalog, false).await })
    };
    eventually("the slow listing asks the slow provider", || {
        asked.load(std::sync::atomic::Ordering::SeqCst) == 1
    })
    .await;
    // Its first answer from the quick provider is in: a fresh list asked
    // while that request was still out would rightly share it.
    let quick_provider = config.providers[1].clone();
    eventually("the slow listing's quick answer is in", || {
        core.state.catalog.known_models(&quick_provider).is_some()
    })
    .await;
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let producer = {
        let (config, state, stop) = (config.clone(), core.state.clone(), stop.clone());
        tokio::spawn(async move {
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                let _ = crate::app::models(&config, &state.catalog, false).await;
                tokio::task::yield_now().await;
            }
        })
    };
    let fresh = {
        let (config, state) = (config.clone(), core.state.clone());
        tokio::spawn(async move { crate::app::models(&config, &state.catalog, true).await })
    };
    // It lists at once: its own request to the quick provider goes out
    // while the slow listing still waits.
    eventually("the fresh list asks the quick provider itself", || {
        quick.listings() == 2
    })
    .await;
    open.send_replace(true);
    let fresh = timeout(Duration::from_secs(20), fresh)
        .await
        .expect("the fresh list ends once the slow provider answers")??;
    let listed = fresh.to_string();
    assert!(listed.contains("slow/model-x") && listed.contains("quick/quick-1"));
    assert_eq!(
        asked.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the slow provider is asked once"
    );
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    producer.await?;
    slow_listing.await??;
    held.abort();
    Ok(())
}

/// A linked host's fresh model list, asked while a listing waits on a
/// provider that never answers, takes that request's failure as its own
/// answer: it returns within its deadline with that provider failed and the
/// others listed, and never asks the provider again. The request fails as
/// late as one listing request can, at the listing client's 20 s limit.
#[tokio::test]
async fn a_linked_fresh_list_behind_a_failing_request_returns_within_its_deadline()
-> anyhow::Result<()> {
    let deadline = crate::session::Request::Backend {
        method: "models".into(),
        params: json!({"refresh": true}),
    }
    .peer_timeout()
    .expect("a linked model list has a deadline");
    let (failing, asked, held) = failing_after("slow", Duration::from_secs(300)).await?;
    let quick = ModelServer::serving(&[("quick-1", "vendor")]).await;
    let config = config_with(vec![failing, quick.provider("quick", Api::Responses)]);
    let (_root, core) = core_with(config.clone(), None);
    let start = {
        let (config, state) = (config.clone(), core.state.clone());
        tokio::spawn(async move { crate::app::models(&config, &state.catalog, false).await })
    };
    eventually("the start's listing asks the slow provider", || {
        asked.load(std::sync::atomic::Ordering::SeqCst) == 1
    })
    .await;
    let asked_at = std::time::Instant::now();
    let linked = crate::app::models(&config, &core.state.catalog, true).await?;
    let took = asked_at.elapsed();
    assert!(
        took < deadline,
        "took {took:?}, past the linked deadline {deadline:?}"
    );
    assert_eq!(
        asked.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the failing provider is asked once"
    );
    let text = linked.to_string();
    assert!(text.contains("quick/quick-1"), "{text}");
    assert!(
        linked["errors"]
            .as_array()
            .is_some_and(|errors| errors.iter().any(|error| error["provider"] == "slow")),
        "{text}"
    );
    start.await??;
    held.abort();
    Ok(())
}

/// A write of an older listing, such as one a caller that went away left
/// running, never lands after a newer one: the kept file stays the newest.
#[test]
fn an_older_listing_write_never_lands_after_a_newer_one() -> anyhow::Result<()> {
    use crate::saved_listing::{SavedListing, load, save_in_order};
    let root = tempfile::tempdir()?;
    let file = root.path().join(crate::saved_listing::FILE);
    let provider = Provider::new(
        "p",
        Api::Responses,
        "http://127.0.0.1:9/v1",
        Credential::Token("p-key".into()),
    );
    let listing = |reference: &str| {
        SavedListing::relisted(
            None,
            std::slice::from_ref(&provider),
            &[reference.to_owned()],
            &[],
            crate::store::utc_now(),
        )
    };
    let written = parking_lot::Mutex::new(0);
    assert!(save_in_order(&file, &written, 2, &listing("p/newer"))?);
    assert!(!save_in_order(&file, &written, 1, &listing("p/older"))?);
    let kept = load(&file).expect("the newer listing is kept");
    assert!(kept.lists(&provider, "p/newer") && !kept.lists(&provider, "p/older"));
    assert!(save_in_order(&file, &written, 3, &listing("p/newest"))?);
    assert!(load(&file).expect("kept").lists(&provider, "p/newest"));
    Ok(())
}

/// A listing runs as the catalog's own task: when the caller that started
/// it goes away, a caller that joined it still gets its answer, within that
/// listing's budget, and the provider is not asked again.
#[tokio::test]
async fn a_joined_listing_whose_first_caller_goes_away_still_answers() -> anyhow::Result<()> {
    let (open, gate) = tokio::sync::watch::channel(false);
    let (gated, asked, held) = gated_provider("gated", &["model-x"], gate).await?;
    let config = config_with(vec![gated]);
    let (_root, core) = core_with(config.clone(), None);
    let first = {
        let (config, state) = (config.clone(), core.state.clone());
        tokio::spawn(async move { crate::app::models(&config, &state.catalog, false).await })
    };
    eventually("the listing asks the provider", || {
        asked.load(std::sync::atomic::Ordering::SeqCst) == 1
    })
    .await;
    let joined = {
        let (config, state) = (config.clone(), core.state.clone());
        tokio::spawn(async move { crate::app::models(&config, &state.catalog, false).await })
    };
    eventually("the second caller joins the listing", || {
        core.state
            .catalog
            .joined
            .load(std::sync::atomic::Ordering::SeqCst)
            == 1
    })
    .await;
    first.abort();
    open.send_replace(true);
    let answer = timeout(Duration::from_secs(20), joined)
        .await
        .expect("the joined caller is answered")??;
    assert!(answer.to_string().contains("gated/model-x"));
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
    held.abort();
    Ok(())
}

/// A listing of the settings in use never joins one of the same providers
/// that is only supposed (`Config::supposed`) and keeps nothing: what it lists
/// is kept, though the provider is asked once for both.
#[tokio::test]
async fn a_listing_never_joins_one_that_is_only_supposed() -> anyhow::Result<()> {
    let (open, gate) = tokio::sync::watch::channel(false);
    let (gated, asked, held) = gated_provider("gated", &["model-x"], gate).await?;
    let config = config_with(vec![gated]);
    let supposed = Config {
        supposed: true,
        ..config.clone()
    };
    let (_root, core) = core_with(config.clone(), None);
    let catalog = &core.state.catalog;
    let (mut without, started) = catalog.flight(&supposed, ListMode::Cached);
    assert!(started);
    let (mut real, _) = catalog.flight(&config, ListMode::Cached);
    open.send_replace(true);
    for landed in [&mut without, &mut real] {
        timeout(Duration::from_secs(5), landed.wait_for(Option::is_some)).await??;
    }
    assert!(catalog.listed_before(&config, "gated/model-x"));
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
    held.abort();
    Ok(())
}

/// A listing every caller left still finishes, and keeps what it listed.
#[tokio::test]
async fn a_listing_every_caller_left_still_finishes_and_keeps_its_listing() -> anyhow::Result<()> {
    let (open, gate) = tokio::sync::watch::channel(false);
    let (gated, asked, held) = gated_provider("gated", &["model-x"], gate).await?;
    let config = config_with(vec![gated.clone()]);
    let root = tempfile::tempdir()?;
    let core = core_in(root.path(), config.clone(), None);
    let caller = {
        let (config, state) = (config.clone(), core.state.clone());
        tokio::spawn(async move { crate::app::models(&config, &state.catalog, false).await })
    };
    eventually("the listing asks the provider", || {
        asked.load(std::sync::atomic::Ordering::SeqCst) == 1
    })
    .await;
    caller.abort();
    open.send_replace(true);
    let file = root.path().join(crate::saved_listing::FILE);
    eventually("the listing is kept", || {
        crate::saved_listing::load(&file).is_some_and(|kept| kept.lists(&gated, "gated/model-x"))
    })
    .await;
    eventually("the listing ends", || {
        core.state.catalog.flights.lock().is_empty()
    })
    .await;
    held.abort();
    Ok(())
}

/// No listing outlives its catalog: the catalog the host keeps aborts the
/// listings in flight when it goes.
#[tokio::test]
async fn a_catalog_that_goes_away_takes_its_listings_with_it() -> anyhow::Result<()> {
    let (silent, held) = silent_provider("silent").await?;
    let config = config_with(vec![silent]);
    let catalog = Catalog::default();
    let (landed, started) = catalog.flight(&config, ListMode::Cached);
    assert!(started);
    let shared = Arc::downgrade(&catalog.shared);
    drop(landed);
    drop(catalog);
    // Well before the provider's request would time out by itself (20 s).
    timeout(Duration::from_secs(5), async {
        while shared.upgrade().is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the listing in flight goes with the catalog");
    held.abort();
    Ok(())
}

/// An onboarding connectivity probe (`check_connection`) reports a signed-out
/// provider's failure to the setup flow without raising a Needs-you card.
#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn check_connection_reports_signed_out_provider_without_raising_a_notice() {
    let mut seat = crate::provider::preset("chatgpt").unwrap().providers[0].clone();
    seat.base_url = "http://127.0.0.1:9/v1".into();
    let (_root, core) = core_with(config_with(vec![seat]), None);

    let error = check_connection(&core).await.unwrap_err().to_string();
    assert!(error.contains("No provider is ready"), "{error}");
    assert!(error.contains("Sign in to ChatGPT"), "{error}");
    assert!(
        core.state.notices.lock().is_empty(),
        "onboarding connectivity check must not raise Needs-you notices: {:?}",
        core.state.notices.lock()
    );
}

/// Readiness states produce specific Needs-you cards (and none while sign-in is
/// in progress), and signing in automatically withdraws any stale card.
#[tokio::test]
async fn sign_in_notices_reflect_readiness_and_withdraw_when_account_becomes_ready() {
    struct MockAccount {
        readiness: Mutex<Readiness>,
        recovered: std::sync::atomic::AtomicBool,
    }
    impl SessionAuth for MockAccount {
        fn credentials<'a>(
            &'a self,
            _rejected: Option<&'a str>,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = Result<river_pilot_harness::SessionCredentials>> + Send + 'a>,
        > {
            Box::pin(async {
                Ok(river_pilot_harness::SessionCredentials {
                    access_token: "tok".into(),
                    headers: Vec::new(),
                })
            })
        }
    }
    impl Account for MockAccount {
        fn ready(&self) -> bool {
            *self.readiness.lock() == Readiness::Ready
        }
        fn signed_in(&self) -> bool {
            *self.readiness.lock() != Readiness::SignedOut
        }
        fn readiness(&self) -> Readiness {
            *self.readiness.lock()
        }
        fn try_recover(&self, _explicit: bool) -> BoxFuture<'_, Result<bool>> {
            Box::pin(async {
                if self
                    .recovered
                    .swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    *self.readiness.lock() = Readiness::Ready;
                    return Ok(true);
                }
                Ok(false)
            })
        }
        fn label(&self) -> String {
            "ChatGPT".into()
        }
    }

    let ok_server = ModelServer::serving(&[("m", "openai")]).await;
    let mut provider = Provider::new(
        "chatgpt",
        Api::Responses,
        ok_server.base_url.clone(),
        Credential::Session("mock".into()),
    );
    provider.name = "ChatGPT".into();
    let (_root, core) = core_with(config_with(vec![provider]), None);
    let mock = Arc::new(MockAccount {
        readiness: Mutex::new(Readiness::Pending),
        recovered: std::sync::atomic::AtomicBool::new(false),
    });
    core.state.catalog.accounts.register("mock", mock.clone());
    let client = RoutedClient::new(core.clone());

    // Pending sign-in: refuses the turn but raises NO Needs-you card.
    let err = format!("{:#}", probe(&client, "chatgpt/m").await.unwrap_err());
    assert!(err.contains("Finish signing in to ChatGPT"), "{err}");
    assert!(core.state.notices.lock().is_empty());

    // RequiresReauth: raises an expired-session card with Open Providers.
    *mock.readiness.lock() = Readiness::RequiresReauth;
    let err = format!("{:#}", probe(&client, "chatgpt/m").await.unwrap_err());
    assert!(err.contains("session expired"), "{err}");
    let notices = core.state.notices.lock().clone();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].title, "Sign in to ChatGPT again");
    assert!(notices[0].text.contains("Your ChatGPT session expired."));
    assert!(notices[0].open_providers);
    assert_eq!(notices[0].account.as_deref(), Some("mock"));

    // SigningOut (failed sign-out): replaces the card in place with sign-out retry guidance.
    *mock.readiness.lock() = Readiness::SigningOut;
    let err = format!("{:#}", probe(&client, "chatgpt/m").await.unwrap_err());
    assert!(err.contains("sign-out did not finish"), "{err}");
    let notices = core.state.notices.lock().clone();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].title, "Finish signing out of ChatGPT");
    assert!(notices[0].open_providers);

    // One-shot recovery succeeds on next use: clears the card and succeeds.
    *mock.readiness.lock() = Readiness::RequiresReauth;
    mock.recovered
        .store(true, std::sync::atomic::Ordering::SeqCst);
    probe(&client, "chatgpt/m").await.unwrap();
    assert!(
        core.state.notices.lock().is_empty(),
        "stale sign-in notice must withdraw once account is ready"
    );
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn chatgpt_reset_rebinds_cached_observations_without_changing_the_login() -> Result<()> {
    let preset = crate::provider::preset("chatgpt").unwrap();
    let model = format!("chatgpt/{}", preset.recommended_model);
    let seat = preset.providers[0].clone();
    let (_root, core) = core_with(config_with(vec![seat.clone()]), None);
    let session = &core.state.chatgpt;
    session.replace_test_account("fixture", "token");
    let client = RoutedClient::new(core.clone());
    let route = route(&core.state, &model).await?;
    let before = client.client_for(route.clone(), &model)?;
    let cached = client.client_for(route.clone(), &model)?;
    assert!(Arc::ptr_eq(&before.client, &cached.client));
    let observer = || scoped_session(&core, &seat, &before.scope_key, before.epoch).unwrap();
    let old = observer();
    let (generation, account) = session.preview_session().unwrap();
    session.invalidate_after_reset(generation, &account).await?;
    let after = client.client_for(route, &model)?;
    assert!(!Arc::ptr_eq(&before.client, &after.client));
    assert!(Arc::ptr_eq(&before.backoff, &after.backoff));
    assert_eq!(before.epoch, after.epoch);
    let url = format!("{}/responses", seat.base_url).parse()?;
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("x-codex-primary-used-percent", "2".parse()?);
    observer().observe_response(&url, &headers);
    headers.insert("x-codex-primary-used-percent", "100".parse()?);
    old.observe_response(&url, &headers);
    assert_eq!(session.usage().unwrap().windows[0].remaining_percent, 98);
    Ok(())
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn chatgpt_usage_follows_only_the_pinned_local_sign_in() {
    let seat = crate::provider::preset("chatgpt").unwrap().providers[0].clone();
    let (_root, core) = core_with(config_with(vec![seat.clone()]), None);
    let session = &core.state.chatgpt;
    session.replace_test_account("fixture-a", "first");
    let pinned = scoped_session(&core, &seat, &session_scope_key("chatgpt"), 1).unwrap();
    let url = format!("{}/responses", seat.base_url).parse().unwrap();
    let reset = chrono::Utc::now().timestamp() + 3600;
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("x-codex-primary-used-percent", "18.5".parse().unwrap());
    headers.insert("x-codex-primary-window-minutes", "120".parse().unwrap());
    headers.insert("x-codex-primary-reset-at", reset.into());
    headers.insert("x-codex-secondary-used-percent", "100".parse().unwrap());
    headers.insert("x-codex-secondary-window-minutes", "2880".parse().unwrap());
    headers.insert("x-codex-credits-unlimited", "0".parse().unwrap());
    headers.insert("x-codex-credits-has-credits", "true".parse().unwrap());
    headers.insert("x-codex-credits-balance", "17.250".parse().unwrap());
    headers.insert("x-codex-other", "not-for-display".parse().unwrap());
    pinned.observe_response(
        &"https://other.invalid/responses".parse().unwrap(),
        &headers,
    );
    assert!(session.usage().is_none());
    pinned.observe_response(&url, &headers);
    let ask = |params| crate::session::Request::Backend {
        method: "provider_limits".into(),
        params,
    };
    let legacy = ask(serde_json::json!({}));
    assert!(legacy.requires().is_none());
    assert_eq!(
        crate::session::handle(&core, crate::action::Actor::User, legacy)
            .await
            .unwrap(),
        serde_json::json!({"accounts":[],"limits":[]})
    );
    let opted_in = ask(serde_json::json!({"chatgpt":"read"}));
    assert_eq!(opted_in.requires(), Some(crate::link::wire::CHATGPT_USAGE));
    let result = crate::session::handle(&core, crate::action::Actor::User, opted_in)
        .await
        .unwrap();
    assert_eq!(result["accounts"], serde_json::json!(["chatgpt"]));
    let data = crate::provider_limits::read_with_chatgpt(&core, false).await;
    assert_eq!(data.accounts, ["chatgpt"]);
    let value = serde_json::to_value(&data.limits[0]).unwrap();
    assert_eq!(value["windows"][0]["label"], "2h");
    assert_eq!(value["windows"][0]["remainingPercent"], 81);
    assert_eq!(
        value["windows"][0]["resetsAt"],
        chrono::DateTime::from_timestamp(reset, 0)
            .unwrap()
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    );
    assert_eq!(value["windows"][1]["label"], "2d");
    assert_eq!(value["windows"][1]["remainingPercent"], 0);
    assert_eq!(
        value["credits"],
        serde_json::json!({"hasCredits": true, "unlimited": false, "balance": "17.250"})
    );
    assert!(!value.to_string().contains("not-for-display"));
    assert!(!value.to_string().contains("fixture-a"));
    assert!(
        crate::provider_limits::read_all_in(&core, crate::provider::presets())
            .await
            .limits
            .is_empty()
    );
    session.replace_test_account("fixture-b", "second");
    pinned.observe_response(&url, &headers);
    assert!(session.usage().is_none());
    let next = scoped_session(&core, &seat, &session_scope_key("chatgpt"), 2).unwrap();
    headers.insert("x-codex-primary-used-percent", "NaN".parse().unwrap());
    headers.insert("x-codex-secondary-used-percent", "123".parse().unwrap());
    headers.insert("x-codex-credits-balance", "$100".parse().unwrap());
    next.observe_response(&url, &headers);
    let credits_only = session.usage().unwrap();
    assert!(credits_only.windows.is_empty());
    assert_eq!(credits_only.credits.unwrap().balance, None);
    session.sign_out().await.unwrap();
    next.observe_response(&url, &headers);
    assert!(session.usage().is_none());
}

/// Starting or finishing a ChatGPT or OAuth sign-in automatically withdraws
/// any open sign-in Needs-you card for that account without waiting for another turn.
#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn chatgpt_sign_in_notification_withdraws_open_sign_in_notice() {
    // Use a model the subscription offers. An excluded ID fails before
    // authentication because signing in cannot make that model available.
    let preset = crate::provider::preset("chatgpt").unwrap();
    let model = format!("chatgpt/{}", preset.recommended_model);
    let mut seat = preset.providers[0].clone();
    seat.base_url = "http://127.0.0.1:9/v1".into();
    let (_root, core) = core_with(config_with(vec![seat]), None);
    let client = RoutedClient::new(core.clone());

    probe(&client, &model).await.unwrap_err();
    assert_eq!(core.state.notices.lock().len(), 1);
    assert_eq!(core.state.notices.lock()[0].title, "Sign in to ChatGPT");

    // Starting a browser sign-in (`pending = true`) withdraws the card while in progress.
    let _url = core.state.chatgpt.begin_relayed().await.unwrap();
    assert!(
        core.state.notices.lock().is_empty(),
        "starting ChatGPT sign-in must clear the open sign-in notice"
    );
    core.state.chatgpt.cancel();

    // After cancelling, another turn raises the card again; completing sign-in (`ready = true`)
    // withdraws it immediately through `set_notify`.
    probe(&client, &model).await.unwrap_err();
    assert_eq!(core.state.notices.lock().len(), 1);
    core.state.chatgpt.replace_test_account("acct-1", "tok-1");
    assert!(
        core.state.notices.lock().is_empty(),
        "finishing ChatGPT sign-in must withdraw the open sign-in notice"
    );

    // Completing sign-out (`!signed_in`) withdraws a stale expired/signing-out notice too.
    crate::errors::show(
        &core,
        crate::errors::Notice {
            open_providers: true,
            account: Some(crate::oauth::CHATGPT.to_owned()),
            ..crate::errors::Notice::new("Finish signing out of ChatGPT", "Retry signing out.")
        },
    );
    assert_eq!(core.state.notices.lock().len(), 1);
    core.state.chatgpt.sign_out().await.unwrap();
    assert!(
        core.state.notices.lock().is_empty(),
        "finishing ChatGPT sign-out must withdraw stale sign-in/sign-out notices"
    );
}

/// Completing an OAuth sign-in withdraws its open sign-in Needs-you card
/// immediately through `sign_ins.set_notify`.
#[tokio::test]
async fn oauth_sign_in_notification_withdraws_open_sign_in_notice() {
    let root = tempfile::tempdir().unwrap();
    let hosted = crate::first_run_tests::stand().await;
    let account = hosted.preset.sign_in.clone();
    let mut providers = hosted.preset.providers.clone();
    providers[0].owner_dialects.clear();
    let config = Config {
        providers,
        sign_ins: BTreeMap::from([(account.clone(), hosted.preset.oauth.clone().unwrap())]),
        ..Config::default()
    };
    let core = core_in(root.path(), config, None);
    let client = RoutedClient::new(core.clone());
    let model = format!("{}/m", hosted.preset.providers[0].id);

    let err = format!("{:#}", probe(&client, &model).await.unwrap_err());
    assert_eq!(
        core.state.notices.lock().len(),
        1,
        "expected sign-in notice for {model}, probe error was: {err}"
    );
    assert_eq!(
        core.state.notices.lock()[0].account.as_deref(),
        Some(account.as_str())
    );

    crate::first_run_tests::sign_in_with(&hosted, &core.state.sign_ins.get(&account).unwrap())
        .await;
    assert!(
        core.state.notices.lock().is_empty(),
        "completing OAuth sign-in must withdraw its open sign-in notice"
    );
}

/// The page the first-run preset itself names, which its service sends.
fn first_run_appeal() -> &'static str {
    let appeal = crate::first_run_tests::first_run().appeal_url.as_str();
    assert!(crate::sharing::https(appeal), "{appeal:?}");
    appeal
}

/// An account blocked while an older River Pilot ran, which kept only that its
/// session ended, is asked about once after the update: the card then says
/// that it is blocked, in place of the one that said to sign in again.
#[tokio::test]
async fn an_account_blocked_before_an_update_is_told_so_after_it() {
    let root = tempfile::tempdir().unwrap();
    let hosted = crate::first_run_tests::stand().await;
    let account = hosted.preset.sign_in.clone();
    let mut providers = hosted.preset.providers.clone();
    providers[0].owner_dialects.clear();
    let config = Config {
        providers,
        sign_ins: BTreeMap::from([(account.clone(), hosted.preset.oauth.clone().unwrap())]),
        ..Config::default()
    };
    let core = core_in(root.path(), config, None);
    let session = core.state.sign_ins.get(&account).unwrap();
    crate::first_run_tests::sign_in_with(&hosted, &session).await;
    hosted.service.lock().refresh_tokens.clear();
    let used = session.credentials(None).await.unwrap().access_token;
    session.credentials(Some(&used)).await.unwrap_err();
    let client = RoutedClient::new(core.clone());
    let model = format!("{}/m", hosted.preset.providers[0].id);
    let error = format!("{:#}", turn(&client, &model).await.unwrap_err());
    assert!(error.contains("session expired"), "{error}");

    // The preset now names its appeal page.
    session.appeals_at(first_run_appeal());
    hosted.service.lock().refusal_page = Some(first_run_appeal());
    let asked = || {
        let service = hosted.service.lock();
        let tokens = service
            .hits
            .iter()
            .filter(|hit| hit.ends_with("/oauth/token"));
        tokens.count()
    };
    let before = asked();
    for _ in 0..2 {
        let error = format!("{:#}", turn(&client, &model).await.unwrap_err());
        assert!(error.contains("account is blocked"), "{error}");
        let notices = core.state.notices.lock().clone();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(notices[0].url.as_deref(), Some(first_run_appeal()));
    }
    assert_eq!(asked(), before + 1);
}

/// A renewal refused for a blocked account raises one card, at once, that says
/// so and links the appeal page. Later turns add no other and ask the server
/// nothing; signing in again takes it down.
#[tokio::test]
async fn a_blocked_account_s_refused_renewal_raises_one_card_to_appeal() {
    let appeal = first_run_appeal();
    let root = tempfile::tempdir().unwrap();
    let hosted = crate::first_run_tests::stand().await;
    let account = hosted.preset.sign_in.clone();
    let mut providers = hosted.preset.providers.clone();
    providers[0].owner_dialects.clear();
    let config = Config {
        providers,
        sign_ins: BTreeMap::from([(account.clone(), hosted.preset.oauth.clone().unwrap())]),
        ..Config::default()
    };
    let core = core_in(root.path(), config, None);
    let session = core.state.sign_ins.get(&account).unwrap();
    crate::first_run_tests::sign_in_with(&hosted, &session).await;
    session.appeals_at(appeal);
    {
        let mut service = hosted.service.lock();
        service.refresh_tokens.clear();
        service.refusal_page = Some(appeal);
    }
    let used = session.credentials(None).await.unwrap().access_token;
    session.credentials(Some(&used)).await.unwrap_err();

    let name = session.display_name();
    let card = |core: &Core| {
        let notices = core.state.notices.lock().clone();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(notices[0].title, format!("Your {name} account is blocked"));
        assert_eq!(notices[0].url.as_deref(), Some(appeal));
        assert_eq!(notices[0].url_label.as_deref(), Some("Submit an appeal"));
        assert!(!notices[0].open_providers && notices[0].sign_in.is_none());
        assert!(!notices[0].text.contains("Sign in"), "{notices:?}");
    };
    card(&core);
    // Put away, it stays away while nothing more is learned of the account.
    core.state.notices.lock().clear();
    session.begin_relayed(43117).await.unwrap();
    session.cancel();
    assert!(core.state.notices.lock().is_empty());

    let hits = hosted.service.lock().hits.len();
    let client = RoutedClient::new(core.clone());
    let model = format!("{}/m", hosted.preset.providers[0].id);
    let error = format!("{:#}", turn(&client, &model).await.unwrap_err());
    assert!(error.contains("account is blocked") && error.contains(appeal));
    assert!(!error.contains("Sign in"), "{error}");
    card(&core);
    // Nor does the window say that the provider waits for a sign-in.
    let config = core.state.config.lock().clone();
    let asked = availability(&core.state.catalog, &config, &model).await;
    assert_eq!(asked["available"], false, "{asked}");
    assert_eq!(asked["waiting"], json!([]), "{asked}");
    let blocked = json!([{"label": name, "appealUrl": appeal}]);
    assert_eq!(asked["blocked"], blocked, "{asked}");
    let reason = asked["reason"].as_str().unwrap();
    assert!(
        reason.ends_with(&account_blocked(&name, appeal)),
        "{reason}"
    );
    assert_eq!(hosted.service.lock().hits.len(), hits, "nothing is asked");

    crate::first_run_tests::sign_in_with(&hosted, &session).await;
    assert!(core.state.notices.lock().is_empty());
}

/// A blocked account does not hide why another provider, the one that the model
/// names, cannot be used.
#[tokio::test]
async fn a_blocked_account_does_not_hide_another_provider_s_refusal() {
    struct Barred;
    impl SessionAuth for Barred {
        fn credentials<'a>(
            &'a self,
            _rejected: Option<&'a str>,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = Result<river_pilot_harness::SessionCredentials>> + Send + 'a>,
        > {
            Box::pin(async { anyhow::bail!("blocked") })
        }
    }
    impl Account for Barred {
        fn ready(&self) -> bool {
            false
        }
        fn readiness(&self) -> Readiness {
            Readiness::Blocked("https://svc.example/appeal")
        }
        fn label(&self) -> String {
            "Svc".into()
        }
    }
    let catalog = Catalog::default();
    catalog.accounts.register("barred", Arc::new(Barred));
    let server = ModelServer::serving(&[("m", "x")]).await;
    let providers = ["barred", "absent"].map(|account| {
        let mut provider = server.provider(account, Api::Responses);
        provider.credential = Credential::Session(account.into());
        provider
    });
    let config = config_with(providers.into());
    let blocked = account_blocked("Svc", "https://svc.example/appeal");
    let asked = availability(&catalog, &config, "absent/m").await;
    let reason = asked["reason"].as_str().unwrap();
    assert!(reason.contains(r#"No sign-in named "absent""#), "{reason}");
    assert!(reason.ends_with(&blocked), "{reason}");
    // Its own is said once.
    let asked = availability(&catalog, &config, "barred/m").await;
    let reason = asked["reason"].as_str().unwrap();
    assert_eq!(reason.matches(&blocked).count(), 1, "{reason}");
}

#[tokio::test]
async fn check_connection_probes_only_the_first_route_of_a_multi_route_sign_in() {
    let hosted = crate::first_run_tests::stand().await;
    hosted.service.lock().sharing = Some(json!({"version": 1, "offered": false}));
    assert_eq!(
        hosted.service.lock().listing["data"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    assert_eq!(hosted.preset.providers.len(), 3);
    let lead_id = hosted.preset.providers[0].id.clone();
    let expected_model = format!("{lead_id}/gpt-fixture");

    // Fresh installation, both preset order and reversed config order: the
    // lead route answers slowly while the sibling routes would answer
    // immediately. Only the preset's first route is probed, once, and the
    // new-thread default stays on its first model.
    for reversed in [false, true] {
        let root = tempfile::tempdir().unwrap();
        crate::first_run_tests::signed_in_as(&hosted, root.path(), &hosted.preset.sign_in).await;
        let mut providers = hosted.preset.providers.clone();
        if reversed {
            providers.reverse();
        }
        let config = Config {
            providers,
            sign_ins: BTreeMap::from([(
                hosted.preset.sign_in.clone(),
                hosted.preset.oauth.clone().unwrap(),
            )]),
            ..Config::default()
        };
        let core = core_in(root.path(), config.clone(), None);
        crate::sharing::offers_in(&core, std::slice::from_ref(&hosted.preset)).await;

        let release = Arc::new(tokio::sync::Notify::new());
        {
            let mut service = hosted.service.lock();
            service.hits.clear();
            service.inference_requests.clear();
            service.hold_inference = Some(release.clone());
        }
        let delayed = release.clone();
        let service = hosted.service.clone();
        let releaser = tokio::spawn(async move {
            // Wait until an inference POST arrives so the slow route is genuinely
            // held while any instant sibling route would already have answered.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while tokio::time::Instant::now() < deadline {
                if service
                    .lock()
                    .hits
                    .iter()
                    .any(|hit| hit.starts_with("POST "))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            delayed.notify_one();
        });

        let ready = check_connection(&core).await.unwrap();
        releaser.await.unwrap();
        hosted.service.lock().hold_inference = None;

        assert_eq!(ready["provider"], lead_id, "reversed={reversed}: {ready}");
        assert_eq!(
            ready["model"], expected_model,
            "reversed={reversed}: {ready}"
        );

        let (posts, requests) = {
            let service = hosted.service.lock();
            let posts: Vec<String> = service
                .hits
                .iter()
                .filter(|hit| hit.starts_with("POST "))
                .cloned()
                .collect();
            (posts, service.inference_requests.clone())
        };
        assert_eq!(
            posts.len(),
            1,
            "reversed={reversed}: expected exactly one inference POST, got {posts:?}"
        );
        assert!(
            posts[0].ends_with("/responses"),
            "reversed={reversed}: expected POST to first route, got {posts:?}"
        );
        assert!(
            !posts
                .iter()
                .any(|hit| hit.ends_with("/messages") || hit.ends_with("/interactions")),
            "reversed={reversed}: secondary routes must not be probed: {posts:?}"
        );
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].contains("gpt-fixture"),
            "reversed={reversed}: expected probe for first model on lead route, got: {}",
            requests[0]
        );

        let default = core
            .state
            .catalog
            .default_for_thread(&config, true)
            .await
            .unwrap();
        assert_eq!(
            default, expected_model,
            "reversed={reversed}: new-thread default must stay on the first route's first model"
        );
    }

    // Even when the listing includes the preset's recommended model on a
    // secondary route, an automatic check still probes only the lead route;
    // an explicitly chosen default on a secondary route is preserved.
    let rec_root = tempfile::tempdir().unwrap();
    crate::first_run_tests::signed_in_as(&hosted, rec_root.path(), &hosted.preset.sign_in).await;
    let saved_listing = hosted.service.lock().listing.clone();
    {
        let mut service = hosted.service.lock();
        service.listing["data"].as_array_mut().unwrap().push(json!({
            "id": hosted.preset.recommended_model,
            "object": "model",
            "owned_by": "anthropic",
        }));
        service.hits.clear();
    }
    let rec_config = Config {
        providers: hosted.preset.providers.clone(),
        sign_ins: BTreeMap::from([(
            hosted.preset.sign_in.clone(),
            hosted.preset.oauth.clone().unwrap(),
        )]),
        ..Config::default()
    };
    let rec_core = core_in(rec_root.path(), rec_config, None);
    crate::sharing::offers_in(&rec_core, std::slice::from_ref(&hosted.preset)).await;
    let ready = check_connection(&rec_core).await.unwrap();
    assert_eq!(ready["provider"], lead_id, "{ready}");
    assert_eq!(ready["model"], expected_model, "{ready}");
    let rec_posts: Vec<String> = hosted
        .service
        .lock()
        .hits
        .iter()
        .filter(|hit| hit.starts_with("POST "))
        .cloned()
        .collect();
    assert_eq!(rec_posts.len(), 1, "{rec_posts:?}");
    assert!(rec_posts[0].ends_with("/responses"), "{rec_posts:?}");
    hosted.service.lock().listing = saved_listing;

    let explicit_root = tempfile::tempdir().unwrap();
    crate::first_run_tests::signed_in_as(&hosted, explicit_root.path(), &hosted.preset.sign_in)
        .await;
    let messages_id = hosted
        .preset
        .providers
        .iter()
        .find(|provider| provider.api == Api::Messages)
        .unwrap()
        .id
        .clone();
    let explicit_model = format!("{messages_id}/claude-fixture");
    let explicit_config = Config {
        providers: hosted.preset.providers.clone(),
        sign_ins: BTreeMap::from([(
            hosted.preset.sign_in.clone(),
            hosted.preset.oauth.clone().unwrap(),
        )]),
        default_model: explicit_model.clone(),
        default_model_explicit: true,
        ..Config::default()
    };
    let explicit_core = core_in(explicit_root.path(), explicit_config, None);
    crate::sharing::offers_in(&explicit_core, std::slice::from_ref(&hosted.preset)).await;
    let explicit_release = Arc::new(tokio::sync::Notify::new());
    {
        let mut service = hosted.service.lock();
        service.hits.clear();
        service.hold_inference = Some(explicit_release.clone());
    }
    let ready = check_connection(&explicit_core).await.unwrap();
    explicit_release.notify_one();
    hosted.service.lock().hold_inference = None;
    assert_eq!(ready["provider"], messages_id, "{ready}");
    assert_eq!(ready["model"], explicit_model, "{ready}");

    // A user's own API-key provider alongside the multi-route sign-in is still
    // probed independently while secondary sign-in routes remain untouched.
    let own = ModelServer::serving(&[("own-model", "vendor")]).await;
    let own_root = tempfile::tempdir().unwrap();
    crate::first_run_tests::signed_in_as(&hosted, own_root.path(), &hosted.preset.sign_in).await;
    {
        let mut service = hosted.service.lock();
        service.hits.clear();
        service.inference_answer = Some((
            503,
            Vec::new(),
            json!({"error": {"code": "upstream_down", "message": "down", "retryable": false}}),
        ));
    }
    let mut providers = hosted.preset.providers.clone();
    providers.push(own.provider("own", Api::Responses));
    let config = Config {
        providers,
        sign_ins: BTreeMap::from([(
            hosted.preset.sign_in.clone(),
            hosted.preset.oauth.clone().unwrap(),
        )]),
        ..Config::default()
    };
    let core = core_in(own_root.path(), config, None);
    crate::sharing::offers_in(&core, std::slice::from_ref(&hosted.preset)).await;
    hosted.service.lock().hits.clear();
    let ready = check_connection(&core).await.unwrap();
    assert_eq!(ready["provider"], "own", "{ready}");
    assert_eq!(ready["model"], "own/own-model", "{ready}");
    let posts: Vec<String> = hosted
        .service
        .lock()
        .hits
        .iter()
        .filter(|hit| hit.starts_with("POST "))
        .cloned()
        .collect();
    assert!(
        !posts
            .iter()
            .any(|hit| hit.ends_with("/messages") || hit.ends_with("/interactions")),
        "secondary routes must not be probed when own provider is present: {posts:?}"
    );
}

#[tokio::test]
async fn check_provider_tests_a_secondary_sign_in_route_directly() {
    let root = tempfile::tempdir().unwrap();
    let hosted = crate::first_run_tests::stand().await;
    crate::first_run_tests::signed_in_as(&hosted, root.path(), &hosted.preset.sign_in).await;
    let config = Config {
        providers: hosted.preset.providers.clone(),
        sign_ins: BTreeMap::from([(
            hosted.preset.sign_in.clone(),
            hosted.preset.oauth.clone().unwrap(),
        )]),
        ..Config::default()
    };
    let core = core_in(root.path(), config.clone(), None);
    let messages_provider = hosted
        .preset
        .providers
        .iter()
        .find(|provider| provider.api == Api::Messages)
        .unwrap()
        .clone();

    // Explicit Settings "Test connection" (`check_provider`) on a secondary
    // route queries that route directly and returns its models.
    hosted.service.lock().hits.clear();
    let answer = crate::app::check_provider(&config, &core.state.catalog, json!(messages_provider))
        .await
        .unwrap();
    assert_eq!(answer["models"], json!(["claude-fixture"]), "{answer}");
    let gets: Vec<String> = hosted
        .service
        .lock()
        .hits
        .iter()
        .filter(|hit| hit.starts_with("GET "))
        .cloned()
        .collect();
    assert!(
        !gets.is_empty(),
        "explicit check_provider must query the server for the secondary route"
    );

    // Pointing that secondary route at its own endpoint proves it is checked
    // directly rather than collapsed onto the sign-in's lead route.
    let direct = ModelServer::serving(&[("claude-direct", "anthropic")]).await;
    let mut direct_messages = messages_provider;
    direct_messages.models.url = Some(format!("{}/models", direct.base_url));
    let answer = crate::app::check_provider(&config, &core.state.catalog, json!(direct_messages))
        .await
        .unwrap();
    assert_eq!(answer["models"], json!(["claude-direct"]), "{answer}");
}

#[tokio::test]
async fn check_connection_reports_failure_when_the_sign_in_lead_route_fails() {
    let root = tempfile::tempdir().unwrap();
    let hosted = crate::first_run_tests::stand().await;
    hosted.service.lock().sharing = Some(json!({"version": 1, "offered": false}));
    crate::first_run_tests::signed_in_as(&hosted, root.path(), &hosted.preset.sign_in).await;
    let config = Config {
        providers: hosted.preset.providers.clone(),
        sign_ins: BTreeMap::from([(
            hosted.preset.sign_in.clone(),
            hosted.preset.oauth.clone().unwrap(),
        )]),
        ..Config::default()
    };
    let core = core_in(root.path(), config, None);
    crate::sharing::offers_in(&core, std::slice::from_ref(&hosted.preset)).await;
    {
        let mut service = hosted.service.lock();
        service.hits.clear();
        service.inference_answer = Some((
            503,
            Vec::new(),
            json!({"error": {"code": "upstream_down", "message": "Service unavailable", "retryable": false}}),
        ));
    }

    let err = format!("{:#}", check_connection(&core).await.unwrap_err());
    assert!(err.contains("No provider is ready"), "{err}");
    assert!(err.contains("upstream_down"), "{err}");
    for secondary in &hosted.preset.providers[1..] {
        assert!(
            !err.contains(&secondary.id),
            "secondary route {} must not be shown as failed: {err}",
            secondary.id
        );
    }
    let posts: Vec<String> = hosted
        .service
        .lock()
        .hits
        .iter()
        .filter(|hit| hit.starts_with("POST "))
        .cloned()
        .collect();
    assert_eq!(
        posts.len(),
        1,
        "expected one probe to lead route: {posts:?}"
    );
    assert!(posts[0].ends_with("/responses"), "{posts:?}");
}

/// Removing an account's last provider takes down its cards, though its
/// sign-in stays set up. Another change to the settings leaves them.
#[tokio::test]
async fn removing_a_provider_takes_its_account_s_cards_down() {
    let hosted = crate::first_run_tests::first_run();
    let account = hosted.sign_in.as_str();
    let mut config = Config {
        providers: hosted.providers.clone(),
        sign_ins: BTreeMap::from([(account.to_owned(), hosted.oauth.clone().unwrap())]),
        ..Config::default()
    };
    let (_root, core) = core_with(config.clone(), None);
    crate::errors::show(&core, blocked_notice(account, "Svc", "https://svc.example"));
    let expired = sign_in_notice(account, "Svc", "Svc", Readiness::RequiresReauth);
    crate::errors::show(&core, expired.unwrap());
    config.providers[0].name = "Renamed".into();
    crate::config::apply_for_test(&core, config.clone()).unwrap();
    assert_eq!(core.state.notices.lock().len(), 2);
    config.providers.clear();
    crate::config::apply_for_test(&core, config).unwrap();
    assert!(core.state.notices.lock().is_empty());
}

/// `RoutedClient` invalidates its cached client when a provider's session
/// account is registered after an earlier attempt saw `session: None`.
#[tokio::test]
async fn routed_client_rebuilds_cached_client_when_session_account_registers() {
    struct ReadyAccount;
    impl SessionAuth for ReadyAccount {
        fn credentials<'a>(
            &'a self,
            _rejected: Option<&'a str>,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = Result<river_pilot_harness::SessionCredentials>> + Send + 'a>,
        > {
            Box::pin(async {
                Ok(river_pilot_harness::SessionCredentials {
                    access_token: "late-token".into(),
                    headers: Vec::new(),
                })
            })
        }
    }
    impl Account for ReadyAccount {
        fn ready(&self) -> bool {
            true
        }
        fn label(&self) -> String {
            "Late".into()
        }
    }

    let ok_server = ModelServer::serving(&[("m", "openai")]).await;
    let provider = Provider::new(
        "late",
        Api::Responses,
        ok_server.base_url.clone(),
        Credential::Session("late-account".into()),
    );
    let (_root, core) = core_with(config_with(vec![provider]), None);
    let client = RoutedClient::new(core.clone());

    // First attempt populates CachedClient with session = None before require_ready fails.
    let err = format!("{:#}", probe(&client, "late/m").await.unwrap_err());
    assert!(err.contains("No sign-in named"), "{err}");

    // Registering the account later must invalidate the cached client so streaming succeeds.
    core.state
        .catalog
        .accounts
        .register("late-account", Arc::new(ReadyAccount));
    probe(&client, "late/m").await.unwrap();
}

/// A fresh model listing deduplicates recovery per unique account and bounds it
/// to the listing budget, so a stalled token endpoint never delays or drops
/// healthy providers' models. Driven with an explicit `Deadline::Signal` so
/// real loopback HTTP I/O never races a fixed wall-clock timer under load.
#[tokio::test]
async fn fresh_model_listing_keeps_healthy_providers_when_recovery_stalls_and_deduplicates_per_account()
 {
    use futures_util::FutureExt;

    struct StalledReauthAccount {
        calls: std::sync::atomic::AtomicUsize,
        started: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }
    impl SessionAuth for StalledReauthAccount {
        fn credentials<'a>(
            &'a self,
            _rejected: Option<&'a str>,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = Result<river_pilot_harness::SessionCredentials>> + Send + 'a>,
        > {
            Box::pin(async { anyhow::bail!("expired") })
        }
    }
    impl Account for StalledReauthAccount {
        fn ready(&self) -> bool {
            false
        }
        fn signed_in(&self) -> bool {
            true
        }
        fn readiness(&self) -> Readiness {
            Readiness::RequiresReauth
        }
        fn try_recover(&self, _explicit: bool) -> BoxFuture<'_, Result<bool>> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(tx) = self.started.lock().take() {
                let _ = tx.send(());
            }
            Box::pin(async {
                futures_util::future::pending::<()>().await;
                Ok(false)
            })
        }
        fn label(&self) -> String {
            "Stalled".into()
        }
    }

    let healthy = ModelServer::serving(&[("fast-1", "vendor")]).await;
    let healthy_provider = healthy.provider("healthy", Api::Responses);
    let mut p1 = Provider::new(
        "stalled-responses",
        Api::Responses,
        "http://127.0.0.1:9/v1",
        Credential::Session("stalled".into()),
    );
    p1.name = "Stalled".into();
    let mut p2 = p1.clone();
    p2.id = "stalled-messages".into();
    p2.api = Api::Messages;

    let config = config_with(vec![p1, p2, healthy_provider.clone()]);
    let catalog = Catalog::default();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let stalled = Arc::new(StalledReauthAccount {
        calls: std::sync::atomic::AtomicUsize::new(0),
        started: Mutex::new(Some(started_tx)),
    });
    catalog.accounts.register("stalled", stalled.clone());

    let (expire_tx, expire_rx) = tokio::sync::oneshot::channel::<()>();
    let deadline = crate::providers::Deadline::Signal(
        async move {
            let _ = expire_rx.await;
        }
        .boxed()
        .shared(),
    );

    let listing = crate::app::list_models_until(&config, &catalog, ListMode::Fresh, deadline);
    let coordinate = async {
        // Wait until the stalled recovery has started AND the healthy provider
        // has finished its real HTTP fetch and populated the catalog while
        // recovery is still blocked, then expire the listing budget.
        started_rx
            .await
            .expect("stalled recovery must start concurrently");
        while catalog.known_models(&healthy_provider).is_none() {
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let _ = expire_tx.send(());
    };

    let (listed, ()) = timeout(Duration::from_secs(10), async {
        tokio::join!(listing, coordinate)
    })
    .await
    .expect("healthy listing must complete concurrently and budget expiration must end stalled recovery");
    let listed = listed.unwrap();

    // Only one recovery attempt was started despite two providers sharing the account.
    assert_eq!(stalled.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    // Healthy provider's models are still returned intact, with zero listing errors.
    assert_eq!(ids(&listed), vec!["healthy/fast-1"], "{listed}");
    assert!(
        listed["errors"].as_array().unwrap().is_empty(),
        "healthy provider must not fail: {listed}"
    );
    // Both providers on the stalled account remain reported as unavailable.
    let unavailable = listed["unavailable"].as_array().unwrap();
    assert_eq!(unavailable.len(), 2, "{listed}");
}

/// Verifies the real `Deadline::At` timer path in `list_models_within` bounds a
/// stalled recovery to the configured budget without racing real I/O (uses a
/// fixed-models healthy provider under Tokio's paused virtual clock).
#[tokio::test(start_paused = true)]
async fn fresh_model_listing_within_real_budget_bounds_stalled_recovery() {
    struct StalledReauthAccount {
        calls: std::sync::atomic::AtomicUsize,
    }
    impl SessionAuth for StalledReauthAccount {
        fn credentials<'a>(
            &'a self,
            _rejected: Option<&'a str>,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = Result<river_pilot_harness::SessionCredentials>> + Send + 'a>,
        > {
            Box::pin(async { anyhow::bail!("expired") })
        }
    }
    impl Account for StalledReauthAccount {
        fn ready(&self) -> bool {
            false
        }
        fn signed_in(&self) -> bool {
            true
        }
        fn readiness(&self) -> Readiness {
            Readiness::RequiresReauth
        }
        fn try_recover(&self, _explicit: bool) -> BoxFuture<'_, Result<bool>> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async {
                futures_util::future::pending::<()>().await;
                Ok(false)
            })
        }
        fn label(&self) -> String {
            "Stalled".into()
        }
    }

    let mut p1 = Provider::new(
        "stalled-responses",
        Api::Responses,
        "http://127.0.0.1:9/v1",
        Credential::Session("stalled".into()),
    );
    p1.name = "Stalled".into();
    let mut p2 = p1.clone();
    p2.id = "stalled-messages".into();
    p2.api = Api::Messages;

    let mut healthy = Provider::new(
        "healthy",
        Api::Responses,
        "http://127.0.0.1:9/v1",
        Credential::None,
    );
    healthy.models.fixed = vec!["fast-1".into()];

    let config = config_with(vec![p1, p2, healthy]);
    let catalog = Catalog::default();
    let stalled = Arc::new(StalledReauthAccount {
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    catalog.accounts.register("stalled", stalled.clone());

    let started = tokio::time::Instant::now();
    let listed = timeout(
        Duration::from_secs(60),
        crate::app::list_models_within(&config, &catalog, ListMode::Fresh, Duration::from_secs(30)),
    )
    .await
    .expect("real budget deadline must bound stalled recovery instead of hanging")
    .unwrap();

    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_secs(30) && elapsed < Duration::from_secs(31),
        "real budget deadline must expire at the 30s budget, elapsed: {elapsed:?}"
    );
    assert_eq!(stalled.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(ids(&listed), vec!["healthy/fast-1"], "{listed}");
    assert_eq!(listed["unavailable"].as_array().unwrap().len(), 2);
}

#[cfg(all(unix, not(target_os = "android"), not(target_vendor = "apple")))]
#[tokio::test(flavor = "multi_thread")]
async fn rustls_provider_http_client_honors_ssl_cert_file_ssl_cert_dir_and_proxy_and_rejects_untrusted()
 {
    use tokio_rustls::{TlsAcceptor, rustls};

    fn make_ca_and_server(
        cn: &str,
    ) -> (
        String,
        Vec<rustls::pki_types::CertificateDer<'static>>,
        rustls::pki_types::PrivateKeyDer<'static>,
    ) {
        let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(rcgen::DnType::CommonName, cn);
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let ca_cert = ca_params.self_signed(&ca_key).unwrap();
        let b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            ca_cert.der().as_ref(),
        );
        let ca_pem = format!("-----BEGIN CERTIFICATE-----\n{b64}\n-----END CERTIFICATE-----\n");
        let issuer = rcgen::Issuer::new(ca_params, ca_key);

        let srv_params = rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned()]).unwrap();
        let srv_key = rcgen::KeyPair::generate().unwrap();
        let srv_cert = srv_params.signed_by(&srv_key, &issuer).unwrap();
        let key_der = rustls::pki_types::PrivateKeyDer::try_from(srv_key.serialize_der()).unwrap();
        (ca_pem, vec![srv_cert.der().clone()], key_der)
    }

    async fn spawn_https_server(
        chain: Vec<rustls::pki_types::CertificateDer<'static>>,
        key: rustls::pki_types::PrivateKeyDer<'static>,
        body: &'static str,
    ) -> (String, JoinHandle<()>) {
        rustls_provider::install_default();
        let cfg = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(cfg));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}/ok", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let mut buf = [0u8; 1024];
                    let _ = tls.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = tls.write_all(resp.as_bytes()).await;
                    let _ = tls.shutdown().await;
                });
            }
        });
        (url, task)
    }

    async fn spawn_http_proxy() -> (String, Arc<Mutex<Vec<String>>>, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = seen.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                seen_clone.lock().push(req);
                let body = "via-proxy";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        (url, seen, task)
    }

    let (trusted_pem, trusted_chain, trusted_key) = make_ca_and_server("Trusted Test CA");
    let (_untrusted_pem, untrusted_chain, untrusted_key) = make_ca_and_server("Untrusted Test CA");

    let (trusted_url, trusted_task) =
        spawn_https_server(trusted_chain, trusted_key, "trusted-ok").await;
    let (untrusted_url, untrusted_task) =
        spawn_https_server(untrusted_chain, untrusted_key, "untrusted").await;
    let (proxy_url, proxy_seen, proxy_task) = spawn_http_proxy().await;

    let temp = tempfile::tempdir().unwrap();
    // Include system CAs (if present) plus the extra CA duplicated twice to
    // verify exact-DER dedup + extra CA verification in a real cold process.
    let system_bundle =
        std::fs::read_to_string("/etc/ssl/certs/ca-certificates.crt").unwrap_or_default();
    let ca_file = temp.path().join("extra-ca.pem");
    std::fs::write(
        &ca_file,
        format!("{system_bundle}\n{trusted_pem}\n{trusted_pem}\n"),
    )
    .unwrap();
    let ca_dir = temp.path().join("certs");
    std::fs::create_dir_all(&ca_dir).unwrap();
    std::fs::write(ca_dir.join("extra-ca.pem"), &trusted_pem).unwrap();

    // Case 1: SSL_CERT_FILE + HTTP_PROXY in a cold child process.
    let mut cmd_file = std::process::Command::new(std::env::current_exe().unwrap());
    river_pilot_harness::fixture::without_profile(&mut cmd_file);
    cmd_file
        .args([
            "providers::tests::rustls_provider_http_client_child_probe",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env_remove("SSL_CERT_DIR")
        .env_remove("HTTPS_PROXY")
        .env_remove("https_proxy")
        .env_remove("ALL_PROXY")
        .env_remove("all_proxy")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .env("SSL_CERT_FILE", &ca_file)
        .env("HTTP_PROXY", &proxy_url)
        .env("RP_TEST_TRUSTED_URL", &trusted_url)
        .env("RP_TEST_UNTRUSTED_URL", &untrusted_url)
        .env("RP_TEST_CHECK_PROXY", "1");
    let out_file = tokio::task::spawn_blocking(move || cmd_file.output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        out_file.status.success(),
        "SSL_CERT_FILE + HTTP_PROXY child failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out_file.stdout),
        String::from_utf8_lossy(&out_file.stderr),
    );
    assert!(
        proxy_seen
            .lock()
            .iter()
            .any(|req| req.contains("proxy-target.example/probe")),
        "expected HTTP_PROXY to receive proxied request: {:?}",
        *proxy_seen.lock()
    );

    // Case 2: SSL_CERT_DIR in a cold child process.
    let mut cmd_dir = std::process::Command::new(std::env::current_exe().unwrap());
    river_pilot_harness::fixture::without_profile(&mut cmd_dir);
    cmd_dir
        .args([
            "providers::tests::rustls_provider_http_client_child_probe",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env_remove("SSL_CERT_FILE")
        .env_remove("HTTP_PROXY")
        .env_remove("http_proxy")
        .env_remove("HTTPS_PROXY")
        .env_remove("https_proxy")
        .env_remove("ALL_PROXY")
        .env_remove("all_proxy")
        .env("SSL_CERT_DIR", &ca_dir)
        .env("RP_TEST_TRUSTED_URL", &trusted_url)
        .env("RP_TEST_UNTRUSTED_URL", &untrusted_url);
    let out_dir = tokio::task::spawn_blocking(move || cmd_dir.output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        out_dir.status.success(),
        "SSL_CERT_DIR child failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out_dir.stdout),
        String::from_utf8_lossy(&out_dir.stderr),
    );

    // Case 3: Per-client TLS options built with `system_roots()` + extra root
    // keep working alongside the shared preconfigured `http_client()`.
    let mut custom_roots = rustls_provider::system_roots().unwrap_or_default();
    custom_roots.push(reqwest::Certificate::from_pem(trusted_pem.as_bytes()).unwrap());
    let custom_client = reqwest::Client::builder()
        .tls_certs_only(custom_roots)
        .build()
        .unwrap();
    let custom_body = custom_client
        .get(&trusted_url)
        .send()
        .await
        .expect("custom per-client TLS roots must trust extra CA")
        .text()
        .await
        .unwrap();
    assert_eq!(custom_body, "trusted-ok");
    assert!(
        custom_client.get(&untrusted_url).send().await.is_err(),
        "custom per-client TLS roots must still reject untrusted CA"
    );

    trusted_task.abort();
    untrusted_task.abort();
    proxy_task.abort();
}

#[cfg(all(unix, not(target_os = "android"), not(target_vendor = "apple")))]
#[tokio::test]
#[ignore = "invoked by rustls_provider_http_client_honors_ssl_cert_file_ssl_cert_dir_and_proxy_and_rejects_untrusted"]
async fn rustls_provider_http_client_child_probe() {
    let Ok(trusted_url) = std::env::var("RP_TEST_TRUSTED_URL") else {
        return;
    };
    rustls_provider::install_default();
    let untrusted_url = std::env::var("RP_TEST_UNTRUSTED_URL").unwrap();

    // Cold build + warm second build must both verify the extra CA and reject
    // an untrusted CA.
    for _ in 0..2 {
        let client = rustls_provider::http_client()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let body = client
            .get(&trusted_url)
            .send()
            .await
            .expect("http_client() must trust extra CA from SSL_CERT_FILE / SSL_CERT_DIR")
            .text()
            .await
            .unwrap();
        assert_eq!(body, "trusted-ok");

        let err = client
            .get(&untrusted_url)
            .send()
            .await
            .expect_err("http_client() must reject untrusted CA");
        assert!(
            err.is_connect() || err.is_request(),
            "expected TLS connect/request error, got: {err:?}"
        );
    }

    if std::env::var("RP_TEST_CHECK_PROXY").as_deref() == Ok("1") {
        let client = rustls_provider::http_client()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let body = client
            .get("http://proxy-target.example/probe")
            .send()
            .await
            .expect("http_client() must honor HTTP_PROXY")
            .text()
            .await
            .unwrap();
        assert_eq!(body, "via-proxy");
    }
}

/// Ordinary desktop model availability (`availability()`) and non-fresh model
/// listings (`list_models(..., fresh = false)`) trigger one-shot automatic
/// recovery for a persisted `requires_reauth` session before blocking sending.
#[tokio::test]
async fn availability_recovers_persisted_requires_reauth_session_before_blocking_submission() {
    struct RecoverableAccount {
        readiness: Mutex<Readiness>,
        succeed: bool,
        attempts: std::sync::atomic::AtomicUsize,
        pending_auto: std::sync::atomic::AtomicBool,
    }
    impl SessionAuth for RecoverableAccount {
        fn credentials<'a>(
            &'a self,
            _rejected: Option<&'a str>,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = Result<river_pilot_harness::SessionCredentials>> + Send + 'a>,
        > {
            Box::pin(async {
                Ok(river_pilot_harness::SessionCredentials {
                    access_token: "healed-tok".into(),
                    headers: Vec::new(),
                })
            })
        }
    }
    impl Account for RecoverableAccount {
        fn excludes_fixed_model(&self, id: &str) -> bool {
            id == "gpt-5.5"
        }
        fn ready(&self) -> bool {
            *self.readiness.lock() == Readiness::Ready
        }
        fn signed_in(&self) -> bool {
            true
        }
        fn readiness(&self) -> Readiness {
            *self.readiness.lock()
        }
        fn try_recover(&self, explicit: bool) -> BoxFuture<'_, Result<bool>> {
            Box::pin(async move {
                if !explicit
                    && !self
                        .pending_auto
                        .swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    return Ok(false);
                }
                self.attempts
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if self.succeed {
                    *self.readiness.lock() = Readiness::Ready;
                    return Ok(true);
                }
                Ok(false)
            })
        }
        fn label(&self) -> String {
            "ChatGPT".into()
        }
    }

    let ok_server = ModelServer::serving(&[("gpt-5.5", "openai")]).await;
    let mut provider = Provider::new(
        "chatgpt",
        Api::Responses,
        ok_server.base_url.clone(),
        Credential::Session("chatgpt".into()),
    );
    provider.name = "ChatGPT".into();
    let config = config_with(vec![provider]);

    // 1. Recoverable session: availability() heals before blocking desktop submission.
    let catalog = Catalog::default();
    let healed = Arc::new(RecoverableAccount {
        readiness: Mutex::new(Readiness::RequiresReauth),
        succeed: true,
        attempts: std::sync::atomic::AtomicUsize::new(0),
        pending_auto: std::sync::atomic::AtomicBool::new(true),
    });
    catalog.accounts.register("chatgpt", healed.clone());
    let answer = availability(&catalog, &config, "chatgpt/gpt-5.5").await;
    assert_eq!(answer["available"], true, "{answer}");
    assert_eq!(healed.attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(healed.ready());

    // 2. Non-fresh list_models also recovers automatically on startup listing.
    let catalog = Catalog::default();
    let healed_list = Arc::new(RecoverableAccount {
        readiness: Mutex::new(Readiness::RequiresReauth),
        succeed: true,
        attempts: std::sync::atomic::AtomicUsize::new(0),
        pending_auto: std::sync::atomic::AtomicBool::new(true),
    });
    catalog.accounts.register("chatgpt", healed_list.clone());
    let listed = crate::app::list_models(&config, &catalog, ListMode::Cached)
        .await
        .unwrap();
    assert_eq!(ids(&listed), vec!["chatgpt/gpt-5.5"]);
    assert_eq!(
        healed_list
            .attempts
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );

    // The first create may itself trigger recovery. The pre-listing choice
    // must not pin an automatic seed to the excluded model.
    let mut fixed = config.clone();
    fixed.providers[0].models.fixed = vec!["gpt-5.5".into(), "gpt-5.5-mini".into()];
    fixed.default_model = "gpt-5.5".into();
    let (root, core) = core_with(fixed, None);
    *healed.readiness.lock() = Readiness::RequiresReauth;
    healed
        .pending_auto
        .store(true, std::sync::atomic::Ordering::SeqCst);
    core.state
        .catalog
        .accounts
        .register("chatgpt", healed.clone());
    let thread = create(&core, root.path(), "gpt-5.5").await.unwrap();
    assert!(healed.ready());
    assert_eq!(thread["model"], "chatgpt/gpt-5.5-mini");

    // 3. Refused session: availability() tries once, reports unavailable, and does not retry.
    let catalog = Catalog::default();
    let refused = Arc::new(RecoverableAccount {
        readiness: Mutex::new(Readiness::RequiresReauth),
        succeed: false,
        attempts: std::sync::atomic::AtomicUsize::new(0),
        pending_auto: std::sync::atomic::AtomicBool::new(true),
    });
    catalog.accounts.register("chatgpt", refused.clone());
    let first = availability(&catalog, &config, "chatgpt/gpt-5.5").await;
    assert_eq!(first["available"], false, "{first}");
    let second = availability(&catalog, &config, "chatgpt/gpt-5.5").await;
    assert_eq!(second["available"], false, "{second}");
    assert_eq!(
        refused.attempts.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

/// For a bare model id, `availability()` runs unrelated healthy provider
/// listings concurrently with stalled account recovery and shares one deadline
/// across recovery, listing, and fallback default lookups.
#[tokio::test]
async fn availability_runs_healthy_listing_concurrently_with_stalled_recovery_within_one_budget() {
    struct StalledAccount;
    impl SessionAuth for StalledAccount {
        fn credentials<'a>(
            &'a self,
            _rejected: Option<&'a str>,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = Result<river_pilot_harness::SessionCredentials>> + Send + 'a>,
        > {
            Box::pin(async { anyhow::bail!("expired") })
        }
    }
    impl Account for StalledAccount {
        fn ready(&self) -> bool {
            false
        }
        fn signed_in(&self) -> bool {
            true
        }
        fn readiness(&self) -> Readiness {
            Readiness::RequiresReauth
        }
        fn try_recover(&self, _explicit: bool) -> BoxFuture<'_, Result<bool>> {
            Box::pin(async {
                futures_util::future::pending::<()>().await;
                Ok(false)
            })
        }
        fn label(&self) -> String {
            "ChatGPT".into()
        }
    }

    // Delayed healthy provider whose `/v1/models` answers after 80 ms.
    let (gate_tx, gate_rx) = tokio::sync::watch::channel(false);
    let (healthy, _asked, task) =
        gated_provider("healthy", &["bare-model", "fallback-model"], gate_rx)
            .await
            .unwrap();
    let mut stalled_provider = Provider::new(
        "chatgpt",
        Api::Responses,
        "http://127.0.0.1:9/v1",
        Credential::Session("stalled".into()),
    );
    stalled_provider.name = "ChatGPT".into();
    let mut config = config_with(vec![stalled_provider, healthy]);
    config.default_model = "healthy/fallback-model".into();

    // Release the healthy provider after 80 ms (well inside the 200 ms shared budget).
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        let _ = gate_tx.send(true);
    });

    // 1. Bare model served by the delayed healthy provider: completes as soon
    // as healthy answers (~80 ms), never waiting for stalled recovery to time out.
    let catalog = Catalog::default();
    catalog
        .accounts
        .register("stalled", Arc::new(StalledAccount));
    let started = Instant::now();
    let answer =
        availability_within(&catalog, &config, "bare-model", Duration::from_millis(300)).await;
    assert_eq!(answer["available"], true, "{answer}");
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "must return as soon as healthy provider answers, elapsed: {:?}",
        started.elapsed()
    );

    // 2. Unserved bare model: delayed healthy provider (80 ms) + stalled recovery
    // + fallback default lookup all run within ONE 150 ms shared budget
    // (never sequential 150 ms recovery + 80 ms listing), and healthy's concurrently
    // cached models supply the fallback default.
    let (gate_tx2, gate_rx2) = tokio::sync::watch::channel(false);
    let (healthy2, _asked2, task2) =
        gated_provider("healthy", &["bare-model", "fallback-model"], gate_rx2)
            .await
            .unwrap();
    let mut stalled_provider2 = Provider::new(
        "chatgpt",
        Api::Responses,
        "http://127.0.0.1:9/v1",
        Credential::Session("stalled".into()),
    );
    stalled_provider2.name = "ChatGPT".into();
    let mut config2 = config_with(vec![stalled_provider2, healthy2]);
    config2.default_model = "healthy/fallback-model".into();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        let _ = gate_tx2.send(true);
    });
    let catalog2 = Catalog::default();
    catalog2
        .accounts
        .register("stalled", Arc::new(StalledAccount));
    let started = Instant::now();
    let missing = availability_within(
        &catalog2,
        &config2,
        "missing-model",
        Duration::from_millis(150),
    )
    .await;
    assert_eq!(missing["available"], false, "{missing}");
    assert_eq!(missing["default"], "healthy/fallback-model", "{missing}");
    assert!(
        started.elapsed() < Duration::from_millis(220),
        "must fit recovery + delayed listing + fallback inside one shared budget, elapsed: {:?}",
        started.elapsed()
    );
    task.abort();
    task2.abort();
}

#[tokio::test]
async fn routed_client_stamps_group_provider_route_effort_and_sent_at_on_answered() {
    use river_pilot_harness::{RouteKind, responses::StreamEvent};

    struct OkAccount;
    impl SessionAuth for OkAccount {
        fn credentials<'a>(
            &'a self,
            _rejected: Option<&'a str>,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = Result<river_pilot_harness::SessionCredentials>> + Send + 'a>,
        > {
            Box::pin(async {
                Ok(river_pilot_harness::SessionCredentials {
                    access_token: "tok".into(),
                    headers: Vec::new(),
                })
            })
        }
    }
    impl Account for OkAccount {
        fn ready(&self) -> bool {
            true
        }
        fn label(&self) -> String {
            "Hosted".into()
        }
    }

    let server = ModelServer::serving(&[("m", "openai")]).await;
    let mut openai = Provider::new(
        "openai",
        Api::Responses,
        server.base_url.clone(),
        Credential::None,
    );
    openai.name = "OpenAI".into();
    openai.preset = "openai".into();
    openai.dialect.efforts = vec!["low".into(), "xhigh".into()];

    let mut anthropic = Provider::new(
        "anthropic",
        Api::Messages,
        server.base_url.clone(),
        Credential::None,
    );
    anthropic.name = "Anthropic".into();
    anthropic.preset = "anthropic".into();
    anthropic.dialect.efforts = vec!["low".into(), "high".into()];

    let mut google = Provider::new(
        "google",
        Api::Interactions,
        server.base_url.clone(),
        Credential::None,
    );
    google.name = "Google".into();
    google.preset = "google".into();
    google.dialect.efforts = vec!["low".into(), "medium".into(), "high".into()];

    let mut gateway = Provider::new(
        "openrouter",
        Api::Chat,
        server.base_url.clone(),
        Credential::None,
    );
    gateway.name = "OpenRouter".into();
    gateway.preset = "openrouter".into();
    gateway.dialect.efforts = vec!["low".into(), "medium".into()];

    // Two providers sharing a preset and session account collapse under the lead's identity.
    let mut lead = Provider::new(
        "hosted-lead",
        Api::Responses,
        server.base_url.clone(),
        Credential::Session("hosted-acct".into()),
    );
    lead.name = "Hosted".into();
    lead.preset = "openrouter".into();
    let mut sibling = Provider::new(
        "hosted-messages",
        Api::Messages,
        server.base_url.clone(),
        Credential::Session("hosted-acct".into()),
    );
    sibling.name = "Hosted · Messages".into();
    sibling.preset = "openrouter".into();
    sibling.dialect.efforts = vec!["medium".into()];

    let (_root, core) = core_with(
        config_with(vec![openai, anthropic, google, gateway, lead, sibling]),
        None,
    );
    core.state
        .catalog
        .accounts
        .register("hosted-acct", Arc::new(OkAccount));
    let client = RoutedClient::new(core.clone());

    for (
        model_ref,
        req_effort,
        expected_provider,
        expected_name,
        expected_route,
        expected_effort,
    ) in [
        (
            "openai/m",
            Some("xhigh"),
            "openai",
            "OpenAI",
            RouteKind::Direct,
            Some("xhigh"),
        ),
        (
            "anthropic/m",
            Some("high"),
            "anthropic",
            "Anthropic",
            RouteKind::Direct,
            Some("high"),
        ),
        (
            "google/m",
            Some("medium"),
            "google",
            "Google",
            RouteKind::Direct,
            Some("medium"),
        ),
        (
            "openrouter/m",
            Some("low"),
            "openrouter",
            "OpenRouter",
            RouteKind::Gateway,
            Some("low"),
        ),
        (
            "hosted-messages/m",
            Some("medium"),
            "hosted-lead",
            "Hosted",
            RouteKind::Gateway,
            Some("medium"),
        ),
    ] {
        let request = Request {
            model: model_ref.into(),
            instructions: String::new(),
            input: vec![river_pilot_harness::Item::user_text("ping")],
            tools: Vec::new(),
            effort: req_effort.map(str::to_owned),
            thread: Some("t-route".into()),
            tools_read_only: false,
            force_tools_none: false,
            web_search: None,
        };
        let (sink, mut events) = mpsc::channel(64);
        let (result, answered) = tokio::join!(client.stream(&request, sink), async {
            let mut answered = None;
            while let Some(event) = events.recv().await {
                if let StreamEvent::Answered(routing) = event {
                    answered = Some(routing);
                }
            }
            answered
        });
        result.unwrap();
        let routing = answered.expect("StreamEvent::Answered emitted");
        assert_eq!(
            routing.provider.as_deref(),
            Some(expected_provider),
            "{model_ref}"
        );
        assert_eq!(
            routing.provider_name.as_deref(),
            Some(expected_name),
            "{model_ref}"
        );
        assert_eq!(routing.route, Some(expected_route), "{model_ref}");
        assert_eq!(routing.effort.as_deref(), expected_effort, "{model_ref}");
        assert!(routing.sent_at.is_some(), "{model_ref}");
    }
}

#[tokio::test]
async fn service_paused_raises_paused_card_and_suppresses_parallel_hammering() {
    let all = Coexisting::new(false).await;
    let hosted_name = all.hosted.preset.name.clone();
    let account = all.hosted.preset.sign_in.clone();
    let key = session_scope_key(&account);
    all.core.state.catalog.set_backoff(
        &key,
        Arc::new(SharedBackoff::with_timings(
            Duration::from_millis(120),
            Duration::from_millis(10),
        )),
    );
    let client_a = RoutedClient::new(all.core.clone());
    let client_b = RoutedClient::new(all.core.clone());

    all.hosted.service.lock().inference_answer = Some((
        503,
        Vec::new(),
        json!({"error": {
            "code": "service_paused",
            "message": "Hosted free tier is temporarily paused. Try again later, or add your own provider in Settings meanwhile.",
            "retryable": false,
            "retry_after_seconds": null,
        }}),
    ));

    // First thread hits `503 service_paused`: tried once, clear message + Needs-you card.
    let before = all.hosted.service.lock().inference.len();
    let error = turn(&client_a, &all.hosted_model()).await.unwrap_err();
    let text = format!("{error:#}");
    assert!(
        matches!(
            error.downcast_ref::<RequestError>(),
            Some(RequestError::Paused { .. })
        ),
        "{error:#}"
    );
    assert!(
        text.starts_with(&format!("{hosted_name} inference is paused.")),
        "{text}"
    );
    assert_eq!(all.hosted.service.lock().inference.len(), before + 1);

    let notices = all.core.state.notices.lock().clone();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(
        notices[0].title,
        format!("{hosted_name} inference is paused")
    );
    assert!(
        notices[0].text.contains("temporarily paused"),
        "{notices:?}"
    );
    assert!(notices[0].open_providers);

    // Second thread (separate RoutedClient) on the same account fails fast via
    // shared pause cooldown with zero additional HTTP calls and no duplicate card.
    let second = turn(&client_b, &all.hosted_model()).await.unwrap_err();
    assert!(
        matches!(
            second.downcast_ref::<RequestError>(),
            Some(RequestError::Paused { .. })
        ),
        "{second:#}"
    );
    assert!(
        format!("{second:#}").starts_with(&format!("{hosted_name} inference is paused.")),
        "{second:#}"
    );
    assert_eq!(
        all.hosted.service.lock().inference.len(),
        before + 1,
        "shared pause cooldown suppressed sibling thread without hitting the server"
    );
    assert_eq!(all.core.state.notices.lock().len(), 1);

    // Once the pause lifts and the cooldown expires, a successful request
    // withdraws the Needs-you pause card automatically.
    all.hosted.service.lock().inference_answer = None;
    tokio::time::sleep(Duration::from_millis(150)).await;
    turn(&client_a, &all.hosted_model()).await.unwrap();
    assert!(
        all.core.state.notices.lock().is_empty(),
        "pause card withdrawn once inference succeeds"
    );
}

#[tokio::test]
async fn blocked_and_unknown_403_refusals_point_at_support_without_retrying() {
    let all = Coexisting::new(false).await;
    let hosted_name = all.hosted.preset.name.clone();
    let client = RoutedClient::new(all.core.clone());

    let expected_account_tag = format!("status:{}", all.hosted.preset.sign_in);
    let before = all.hosted.service.lock().inference.len();
    all.hosted.service.lock().inference_answer = Some((
        403,
        Vec::new(),
        json!({"error": {
            "code": "blocked",
            "message": "This account is blocked.",
            "retryable": false,
        }}),
    ));
    let err = turn(&client, &all.hosted_model()).await.unwrap_err();
    assert!(matches!(
        err.downcast_ref::<RequestError>(),
        Some(RequestError::Refused { code, .. }) if code == "blocked"
    ));
    let notices = all.core.state.notices.lock().clone();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(
        notices[0].title,
        format!("Your {hosted_name} account is blocked")
    );
    assert!(notices[0].text.contains("support"), "{notices:?}");
    assert_eq!(
        notices[0].account.as_deref(),
        Some(expected_account_tag.as_str())
    );

    all.hosted.service.lock().inference_answer = Some((
        403,
        Vec::new(),
        json!({"error": {
            "code": "custom_denied",
            "message": "Access from this network is restricted.",
            "retryable": false,
        }}),
    ));
    let err = turn(&client, &all.hosted_model()).await.unwrap_err();
    assert!(matches!(
        err.downcast_ref::<RequestError>(),
        Some(RequestError::Refused { code, .. }) if code == "custom_denied"
    ));

    // Neither was retried (1 HTTP request each), and the second refusal
    // replaced the first in place via `Notice.account` (strictly 1 card/account).
    assert_eq!(all.hosted.service.lock().inference.len(), before + 2);
    let notices = all.core.state.notices.lock().clone();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(
        notices[0].title,
        format!("{hosted_name} refused the request")
    );
    assert!(
        notices[0]
            .text
            .contains("Access from this network is restricted."),
        "{notices:?}"
    );
    assert!(notices[0].text.contains("support"), "{notices:?}");
    assert_eq!(
        notices[0].account.as_deref(),
        Some(expected_account_tag.as_str())
    );

    // Withdrawn automatically via `withdraw_account` once a request succeeds.
    all.hosted.service.lock().inference_answer = None;
    turn(&client, &all.hosted_model()).await.unwrap();
    assert!(all.core.state.notices.lock().is_empty());
}

#[tokio::test]
async fn client_required_403_is_non_retryable_raises_single_update_card_and_withdraws_on_recovery()
{
    let all = Coexisting::new(false).await;
    let hosted_name = all.hosted.preset.name.clone();
    let client_a = RoutedClient::new(all.core.clone());
    let client_b = RoutedClient::new(all.core.clone());

    let before = all.hosted.service.lock().inference.len();
    all.hosted.service.lock().inference_answer = Some((
        403,
        Vec::new(),
        json!({"error": {
            "code": "client_required",
            "message": "This client build is not accepted.",
            "retryable": false,
        }}),
    ));

    let err_a = turn(&client_a, &all.hosted_model()).await.unwrap_err();
    let err_b = turn(&client_b, &all.hosted_model()).await.unwrap_err();
    for err in [&err_a, &err_b] {
        assert!(
            matches!(
                err.downcast_ref::<RequestError>(),
                Some(RequestError::Refused { code, .. }) if code == "client_required"
            ),
            "{err:#}"
        );
        let text = format!("{err:#}");
        assert!(
            text.contains(&format!(
                "This River Pilot build isn't accepted by {hosted_name}; update River Pilot."
            )),
            "{text}"
        );
    }
    // Neither call was retried (1 HTTP request per client).
    assert_eq!(all.hosted.service.lock().inference.len(), before + 2);

    // Strictly ONE account-level card with `openUpdate: true` across both threads.
    let notices = all.core.state.notices.lock().clone();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(
        notices[0].title,
        format!("Update River Pilot to use {hosted_name}")
    );
    assert!(
        notices[0].text.contains("Update River Pilot"),
        "{notices:?}"
    );
    assert!(notices[0].open_update);
    assert_eq!(
        serde_json::to_value(&notices[0]).unwrap()["openUpdate"],
        true
    );

    // Withdrawn automatically once a request succeeds.
    all.hosted.service.lock().inference_answer = None;
    turn(&client_a, &all.hosted_model()).await.unwrap();
    assert!(all.core.state.notices.lock().is_empty());
}

#[tokio::test]
async fn shared_account_backoff_coordinates_across_clients_and_isolates_sign_in_epochs() {
    let all = Coexisting::new(false).await;
    let account = all.hosted.preset.sign_in.clone();
    let key = session_scope_key(&account);
    let shared = Arc::new(SharedBackoff::with_timings(
        Duration::from_secs(30),
        Duration::from_millis(20),
    ));
    all.core.state.catalog.set_backoff(&key, shared.clone());

    // Put the signed-in account into a short busy window; a RoutedClient
    // hitting it must wait out the shared gate and emit provider + Account scope.
    let _ = shared.record_rate_limit(
        "gpt-fixture",
        0,
        Some(Duration::from_millis(120)),
        Duration::from_millis(20),
        river_pilot_harness::BusyScope::Account,
        "account busy".into(),
    );
    let client = RoutedClient::new(all.core.clone());
    let started = Instant::now();
    let (sink, mut rx) = mpsc::channel(64);
    let req = Request {
        model: all.hosted_model(),
        instructions: String::new(),
        input: vec![river_pilot_harness::Item::user_text("hi")],
        tools: vec![],
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    let (res, events) = tokio::join!(client.stream(&req, sink), async {
        let mut seen = Vec::new();
        while let Some(ev) = rx.recv().await {
            seen.push(ev);
        }
        seen
    });
    res.unwrap();
    assert!(started.elapsed() >= Duration::from_millis(110));
    let retry_event = events.iter().find_map(|ev| match ev {
        river_pilot_harness::responses::StreamEvent::Retry {
            retry: Some(retry), ..
        } => Some(retry),
        _ => None,
    });
    let retry = retry_event.expect("emitted shared backoff retry event");
    assert_eq!(
        retry.provider.as_deref(),
        Some(all.hosted.preset.name.as_str())
    );
    assert_eq!(
        retry.busy_scope,
        Some(river_pilot_harness::BusyScope::Account)
    );
    assert!(retry.rate_limited_since.is_some());

    // An explicit credential change bumps the epoch, replaces the backoff gate
    // with a fresh unpaused one, and withdraws any status notice atomically.
    shared.record_paused("paused".into());
    let (epoch_before, gate_before) = all.core.state.catalog.account_epoch_and_backoff(&key);
    assert!(gate_before.is_paused());
    let epoch_after = credential_changed(&all.core, &account);
    assert_eq!(epoch_after, epoch_before + 1);
    let (cur_epoch, next_gate) = all.core.state.catalog.account_epoch_and_backoff(&key);
    assert_eq!(cur_epoch, epoch_after);
    assert!(!next_gate.is_paused());
    assert!(!Arc::ptr_eq(&gate_before, &next_gate));

    // Read-only busy check must not allocate entries for unknown keys.
    let unknown_key = session_scope_key("never-configured-account");
    assert!(!all.core.state.catalog.is_backoff_busy(&unknown_key));
    assert!(
        !all.core
            .state
            .catalog
            .account_epochs
            .lock()
            .contains_key(&unknown_key)
    );

    // Mid-backoff account switch (sign-out + sign into a new account bumping
    // the explicit epoch) pins active retries to their original epoch so a
    // sleeping retry fails instead of sending the new account's token under the
    // old epoch's SharedBackoff, while a subsequent turn uses the new gate.
    let all = Coexisting::new(false).await;
    let account = all.hosted.preset.sign_in.clone();
    let session = all.core.state.sign_ins.get(&account).unwrap();
    let key = session_scope_key(&account);
    let shared = Arc::new(SharedBackoff::with_timings(
        Duration::from_secs(30),
        Duration::from_millis(10),
    ));
    all.core.state.catalog.set_backoff(&key, shared.clone());
    let epoch_before_switch = all.core.state.catalog.current_epoch(&key);
    let client = RoutedClient::new(all.core.clone());
    let model = all.hosted_model();
    turn(&client, &model).await.unwrap();
    let _ = shared.record_rate_limit(
        "gpt-fixture",
        0,
        Some(Duration::from_millis(350)),
        Duration::from_millis(10),
        river_pilot_harness::BusyScope::Account,
        "busy before account switch".into(),
    );
    let before_hits = all.hosted.service.lock().inference.len();
    let (sink, mut rx) = mpsc::channel(32);
    let req = Request {
        model: model.clone(),
        instructions: String::new(),
        input: vec![river_pilot_harness::Item::user_text("hi")],
        tools: vec![],
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    let in_flight = tokio::spawn(async move { (client.stream(&req, sink).await, client) });
    let entered_backoff = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(ev) = rx.recv().await {
            if matches!(
                ev,
                river_pilot_harness::responses::StreamEvent::Retry { retry: Some(_), .. }
            ) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap();
    assert!(entered_backoff, "in_flight entered shared backoff");
    session.sign_out().await.unwrap();
    crate::first_run_tests::sign_in_with(&all.hosted, &session).await;
    assert!(all.core.state.catalog.current_epoch(&key) > epoch_before_switch);
    let (res, client) = in_flight.await.unwrap();
    let err = res.unwrap_err();
    assert!(
        format!("{err:#}").contains("sign-in changed"),
        "expected epoch-pin failure after account switch mid-backoff: {err:#}"
    );
    assert_eq!(
        all.hosted.service.lock().inference.len(),
        before_hits,
        "stale retry after account switch must not send the new account's token"
    );
    turn(&client, &model).await.unwrap();
}

#[tokio::test]
async fn stale_in_flight_success_does_not_withdraw_newer_pause_or_refusal_card() {
    use axum::{Router, body::Body, http::StatusCode, response::Response, routing::post};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::{Barrier, Notify};

    let paused = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Notify::new());
    let app = Router::new().route(
        "/v1/responses",
        post({
            let paused = paused.clone();
            let entered = entered.clone();
            let release = release.clone();
            move || {
                let paused = paused.clone();
                let entered = entered.clone();
                let release = release.clone();
                async move {
                    if paused.load(Ordering::SeqCst) {
                        return Response::builder()
                            .status(StatusCode::SERVICE_UNAVAILABLE)
                            .header("content-type", "application/json")
                            .body(Body::from(
                                json!({"error": {
                                    "code": "service_paused",
                                    "message": "Paused meanwhile.",
                                    "retryable": false,
                                }})
                                .to_string(),
                            ))
                            .unwrap();
                    }
                    let stream = futures_util::stream::unfold(
                        (0u8, Some((entered, release))),
                        move |(step, ctx)| async move {
                            match step {
                                0 => Some((
                                    Ok::<_, std::io::Error>(
                                        "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"message\",\"id\":\"m1\",\"role\":\"assistant\",\"content\":[]}}\n\n"
                                            .to_owned(),
                                    ),
                                    (1, ctx),
                                )),
                                1 => {
                                    let (entered, release) = ctx.unwrap();
                                    entered.wait().await;
                                    release.notified().await;
                                    Some((
                                        Ok(concat!(
                                            "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"id\":\"m1\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}}\n\n",
                                            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"m1\",\"usage\":{\"total_tokens\":1}}}\n\n"
                                        )
                                        .to_owned()),
                                        (2, None),
                                    ))
                                }
                                _ => None,
                            }
                        },
                    );
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(Body::from_stream(stream))
                        .unwrap()
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut provider = Provider::new(
        "hosted",
        Api::Responses,
        base_url,
        river_pilot_harness::Credential::Token("key".into()),
    );
    provider.name = "Hosted".into();
    let root = tempfile::tempdir().unwrap();
    let core = core_in(root.path(), config_with(vec![provider]), None);
    core.state.catalog.set_backoff(
        "provider:hosted",
        Arc::new(SharedBackoff::with_timings(
            Duration::from_millis(120),
            Duration::from_millis(10),
        )),
    );

    // 1. Stream A opens in generation 0 and stays open on the server.
    let client_a = RoutedClient::new(core.clone());
    let task_a = tokio::spawn(async move { turn(&client_a, "hosted/m").await });
    entered.wait().await;

    // 2. Service pauses; Stream B hits `503 service_paused`, bumping generation
    //    and showing the Needs-you pause card.
    paused.store(true, Ordering::SeqCst);
    let client_b = RoutedClient::new(core.clone());
    let err_b = turn(&client_b, "hosted/m").await.unwrap_err();
    assert!(matches!(
        err_b.downcast_ref::<RequestError>(),
        Some(RequestError::Paused { .. })
    ));
    assert_eq!(core.state.notices.lock().len(), 1);
    assert_eq!(
        core.state.notices.lock()[0].title,
        "Hosted inference is paused"
    );

    // 3. Pre-existing Stream A now finishes `Ok`: it MUST NOT withdraw the live
    //    pause card created after it began.
    release.notify_one();
    task_a.await.unwrap().unwrap();
    assert_eq!(
        core.state.notices.lock().len(),
        1,
        "stale in-flight success must not withdraw a newer pause notice"
    );

    // 4. After pause lifts and cooldown elapses, a new request completes and
    //    withdraws the pause card automatically.
    paused.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let client_c = RoutedClient::new(core.clone());
    let task_c = tokio::spawn(async move { turn(&client_c, "hosted/m").await });
    entered.wait().await;
    release.notify_one();
    task_c.await.unwrap().unwrap();
    assert!(
        core.state.notices.lock().is_empty(),
        "post-recovery success withdraws the pause card"
    );
}

#[tokio::test]
async fn stream_from_previous_sign_in_epoch_does_not_withdraw_new_account_notice() {
    use axum::{Router, body::Body, http::StatusCode, response::Response, routing::post};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::{Barrier, watch};

    let blocked = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(Barrier::new(2));
    let (release_tx, release_rx) = watch::channel(false);
    let app = Router::new().route(
        "/v1/responses",
        post({
            let blocked = blocked.clone();
            let entered = entered.clone();
            let release_rx = release_rx.clone();
            move || {
                let blocked = blocked.clone();
                let entered = entered.clone();
                let release_rx = release_rx.clone();
                async move {
                    if blocked.load(Ordering::SeqCst) {
                        return Response::builder()
                            .status(StatusCode::FORBIDDEN)
                            .header("content-type", "application/json")
                            .body(Body::from(
                                json!({"error": {
                                    "code": "blocked",
                                    "message": "New account is blocked.",
                                    "retryable": false,
                                }})
                                .to_string(),
                            ))
                            .unwrap();
                    }
                    let stream = futures_util::stream::unfold(
                        (0u8, Some((entered, release_rx))),
                        move |(step, ctx)| async move {
                            match step {
                                0 => Some((
                                    Ok::<_, std::io::Error>(
                                        "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"message\",\"id\":\"m1\",\"role\":\"assistant\",\"content\":[]}}\n\n"
                                            .to_owned(),
                                    ),
                                    (1, ctx),
                                )),
                                1 => {
                                    let (entered, mut release_rx) = ctx.unwrap();
                                    entered.wait().await;
                                    let _ = release_rx.wait_for(|released| *released).await;
                                    Some((
                                        Ok(concat!(
                                            "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"id\":\"m1\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}}\n\n",
                                            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"m1\",\"usage\":{\"total_tokens\":1}}}\n\n"
                                        )
                                        .to_owned()),
                                        (2, None),
                                    ))
                                }
                                _ => None,
                            }
                        },
                    );
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(Body::from_stream(stream))
                        .unwrap()
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let held_base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    // Set up a signed-in OAuth account whose Responses provider points at our
    // held mock server so stream A stays open across an account switch.
    let all = Coexisting::new(false).await;
    let hosted_name = all.hosted.preset.name.clone();
    let account = all.hosted.preset.sign_in.clone();
    let model = all.hosted_model();
    let hosted_responses_id = model.split_once('/').unwrap().0.to_owned();
    {
        let mut config = all.core.state.config.lock();
        let provider = config
            .providers
            .iter_mut()
            .find(|p| p.id == hosted_responses_id)
            .unwrap();
        provider.base_url = held_base_url;
    }

    // 1. Stream A opens on sign-in epoch 1 and stays open on the server.
    let client_a = RoutedClient::new(all.core.clone());
    let model_a = model.clone();
    let task_a = tokio::spawn(async move { turn(&client_a, &model_a).await });
    entered.wait().await;

    // 2. User switches to a new sign-in (epoch 2), and the new account gets `403 blocked`.
    let session = all.core.state.sign_ins.get(&account).unwrap();
    let epoch1 = session.epoch();
    session.sign_out().await.unwrap();
    crate::first_run_tests::sign_in_with(&all.hosted, &session).await;
    assert!(session.epoch() > epoch1);
    blocked.store(true, Ordering::SeqCst);
    let client_b = RoutedClient::new(all.core.clone());
    let err_b = turn(&client_b, &model).await.unwrap_err();
    assert!(matches!(
        err_b.downcast_ref::<RequestError>(),
        Some(RequestError::Refused { code, .. }) if code == "blocked"
    ));
    assert_eq!(all.core.state.notices.lock().len(), 1);
    assert_eq!(
        all.core.state.notices.lock()[0].title,
        format!("Your {hosted_name} account is blocked")
    );

    // 3. Stream A (opened on epoch 1) now finishes `Ok`: it MUST NOT withdraw
    //    epoch 2's active blocked notice even though epoch 1's own backoff gate
    //    never recorded a refusal.
    let _ = release_tx.send(true);
    task_a.await.unwrap().unwrap();
    assert_eq!(
        all.core.state.notices.lock().len(),
        1,
        "completion from a previous sign-in epoch must not withdraw the current account's notice"
    );

    // 4. Once epoch 2 itself recovers and completes a request, epoch 2 withdraws the card.
    blocked.store(false, Ordering::SeqCst);
    let client_c = RoutedClient::new(all.core.clone());
    let model_c = model.clone();
    let task_c = tokio::spawn(async move { turn(&client_c, &model_c).await });
    entered.wait().await;
    task_c.await.unwrap().unwrap();
    assert!(
        all.core.state.notices.lock().is_empty(),
        "current sign-in epoch success withdraws its own notice"
    );
}

#[tokio::test]
async fn explicit_epoch_stale_refusal_after_key_replacement_does_not_publish() {
    use axum::{
        Router,
        body::Body,
        http::{HeaderMap, StatusCode},
        response::Response,
        routing::post,
    };
    use tokio::sync::Notify;

    struct MemorySecrets(Mutex<std::collections::BTreeMap<String, String>>);
    impl crate::api_keys::Secrets for MemorySecrets {
        fn save(&self, account: &str, key: &str) -> Result<()> {
            self.0.lock().insert(account.to_owned(), key.to_owned());
            Ok(())
        }
        fn read(&self, account: &str) -> Result<String> {
            self.0
                .lock()
                .get(account)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("missing key"))
        }
        fn delete(&self, account: &str) -> Result<()> {
            self.0.lock().remove(account);
            Ok(())
        }
    }

    let first_entered = Arc::new(Notify::new());
    let release_first = Arc::new(Notify::new());
    let app = Router::new().route(
        "/v1/responses",
        post({
            let first_entered = first_entered.clone();
            let release_first = release_first.clone();
            move |headers: HeaderMap| {
                let first_entered = first_entered.clone();
                let release_first = release_first.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == "Bearer key-a" {
                        first_entered.notify_one();
                        release_first.notified().await;
                        return Response::builder()
                            .status(StatusCode::FORBIDDEN)
                            .header("content-type", "application/json")
                            .body(Body::from(
                                json!({"error": {
                                    "code": "blocked",
                                    "message": "Key A is blocked.",
                                    "retryable": false,
                                }})
                                .to_string(),
                            ))
                            .unwrap();
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(Body::from(concat!(
                            "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"id\":\"m1\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}}\n\n",
                            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"m1\",\"usage\":{\"total_tokens\":1}}}\n\n"
                        )))
                        .unwrap()
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let root = tempfile::tempdir().unwrap();
    let config_path = root.path().join("config.toml");
    let secrets = Arc::new(MemorySecrets(Mutex::new(std::collections::BTreeMap::new())));
    let core = core_in(root.path(), config_with(Vec::new()), None);
    let patch_provider = |token: &str| {
        json!({
            "providers": [{
                "id": "keyed",
                "name": "Keyed",
                "api": "responses",
                "baseUrl": base_url,
                "credential": format!("token:{token}"),
            }]
        })
    };

    crate::config::patch_at_keeping_keys_in(
        &core,
        secrets.clone(),
        &config_path,
        patch_provider("key-a"),
    )
    .unwrap();
    let account = crate::api_keys::account_for(&config_path, "keyed");
    let scope_key = session_scope_key(&account);
    let epoch_a = core.state.catalog.current_epoch(&scope_key);
    let client_a = RoutedClient::new(core.clone());
    let in_flight_a = tokio::spawn(async move { turn(&client_a, "keyed/m").await });
    first_entered.notified().await;

    crate::config::patch_at_keeping_keys_in(
        &core,
        secrets.clone(),
        &config_path,
        patch_provider("key-b"),
    )
    .unwrap();
    assert_eq!(core.state.catalog.current_epoch(&scope_key), epoch_a + 1);

    release_first.notify_one();
    let err = in_flight_a.await.unwrap().unwrap_err();
    assert!(matches!(
        err.downcast_ref::<RequestError>(),
        Some(RequestError::Refused { code, .. }) if code == "blocked"
    ));
    assert!(
        core.state.notices.lock().is_empty(),
        "stale refusal from key A after replacement with key B must not publish a card"
    );

    let client_b = RoutedClient::new(core.clone());
    turn(&client_b, "keyed/m").await.unwrap();
    assert!(core.state.notices.lock().is_empty());
}

#[tokio::test]
async fn explicit_epoch_stale_success_does_not_withdraw_new_card_and_never_reads_secrets_under_lock()
 {
    use axum::{
        Router,
        body::Body,
        http::{HeaderMap, StatusCode},
        response::Response,
        routing::post,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    struct GuardedSecrets {
        core: Core,
        values: Mutex<std::collections::BTreeMap<String, String>>,
        reads: AtomicUsize,
    }
    impl crate::api_keys::Secrets for GuardedSecrets {
        fn save(&self, account: &str, key: &str) -> Result<()> {
            assert!(
                self.core.state.notices.try_lock().is_some(),
                "secret save must never run under core.state.notices"
            );
            assert!(
                self.core.state.catalog.account_epochs.try_lock().is_some(),
                "secret save must never run under account_epochs"
            );
            self.values
                .lock()
                .insert(account.to_owned(), key.to_owned());
            Ok(())
        }
        fn read(&self, account: &str) -> Result<String> {
            assert!(
                self.core.state.notices.try_lock().is_some(),
                "secret read must never run under core.state.notices"
            );
            assert!(
                self.core.state.catalog.account_epochs.try_lock().is_some(),
                "secret read must never run under account_epochs"
            );
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.values
                .lock()
                .get(account)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("missing key"))
        }
        fn delete(&self, account: &str) -> Result<()> {
            self.values.lock().remove(account);
            Ok(())
        }
    }

    let first_entered = Arc::new(Notify::new());
    let release_first = Arc::new(Notify::new());
    let app = Router::new().route(
        "/v1/responses",
        post({
            let first_entered = first_entered.clone();
            let release_first = release_first.clone();
            move |headers: HeaderMap| {
                let first_entered = first_entered.clone();
                let release_first = release_first.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == "Bearer key-a" {
                        first_entered.notify_one();
                        release_first.notified().await;
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/event-stream")
                            .body(Body::from(concat!(
                                "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"id\":\"m1\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}}\n\n",
                                "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"m1\",\"usage\":{\"total_tokens\":1}}}\n\n"
                            )))
                            .unwrap();
                    }
                    Response::builder()
                        .status(StatusCode::FORBIDDEN)
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({"error": {
                                "code": "blocked",
                                "message": "Key B is blocked.",
                                "retryable": false,
                            }})
                            .to_string(),
                        ))
                        .unwrap()
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let root = tempfile::tempdir().unwrap();
    let config_path = root.path().join("config.toml");
    let core = core_in(root.path(), config_with(Vec::new()), None);
    let secrets = Arc::new(GuardedSecrets {
        core: core.clone(),
        values: Mutex::new(std::collections::BTreeMap::new()),
        reads: AtomicUsize::new(0),
    });
    let patch_provider = |token: &str| {
        json!({
            "providers": [{
                "id": "keyed",
                "name": "Keyed",
                "api": "responses",
                "baseUrl": base_url,
                "credential": format!("token:{token}"),
            }]
        })
    };

    crate::config::patch_at_keeping_keys_in(
        &core,
        secrets.clone(),
        &config_path,
        patch_provider("key-a"),
    )
    .unwrap();
    let client_a = RoutedClient::new(core.clone());
    let in_flight_a = tokio::spawn(async move { turn(&client_a, "keyed/m").await });
    first_entered.notified().await;

    crate::config::patch_at_keeping_keys_in(
        &core,
        secrets.clone(),
        &config_path,
        patch_provider("key-b"),
    )
    .unwrap();
    let client_b = RoutedClient::new(core.clone());
    let _ = turn(&client_b, "keyed/m").await.unwrap_err();
    let notices_before = core.state.notices.lock().clone();
    assert_eq!(notices_before.len(), 1);
    assert!(notices_before[0].text.contains("Key B is blocked."));

    let reads_before_completion = secrets.reads.load(Ordering::SeqCst);
    release_first.notify_one();
    in_flight_a.await.unwrap().unwrap();
    assert_eq!(
        secrets.reads.load(Ordering::SeqCst),
        reads_before_completion,
        "post-success withdrawal must never read secrets"
    );
    let remaining = core.state.notices.lock().clone();
    assert_eq!(remaining.len(), 1);
    assert!(remaining[0].text.contains("Key B is blocked."));
}

#[tokio::test]
async fn explicit_epoch_cold_start_delayed_secret_read_never_poisons_replacement_key() {
    use axum::{
        Router,
        body::Body,
        http::{HeaderMap, StatusCode},
        response::Response,
        routing::post,
    };
    use std::sync::{
        Barrier,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    struct StagedColdStartSecrets {
        core: Core,
        values: Mutex<std::collections::BTreeMap<String, String>>,
        hold_first_pinned_read: AtomicBool,
        entered: Arc<Barrier>,
        release: Arc<Barrier>,
    }
    impl crate::api_keys::Secrets for StagedColdStartSecrets {
        fn save(&self, account: &str, key: &str) -> Result<()> {
            self.values
                .lock()
                .insert(account.to_owned(), key.to_owned());
            Ok(())
        }
        fn read(&self, account: &str) -> Result<String> {
            assert!(self.core.state.notices.try_lock().is_some());
            assert!(self.core.state.catalog.account_epochs.try_lock().is_some());
            let value = self
                .values
                .lock()
                .get(account)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("missing key"))?;
            if value == "key-a" && self.hold_first_pinned_read.swap(false, Ordering::SeqCst) {
                self.entered.wait();
                self.release.wait();
            }
            Ok(value)
        }
        fn delete(&self, account: &str) -> Result<()> {
            self.values.lock().remove(account);
            Ok(())
        }
    }

    let key_a_hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/v1/responses",
        post({
            let key_a_hits = key_a_hits.clone();
            move |headers: HeaderMap| {
                let key_a_hits = key_a_hits.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == "Bearer key-a" {
                        key_a_hits.fetch_add(1, Ordering::SeqCst);
                        return Response::builder()
                            .status(StatusCode::FORBIDDEN)
                            .header("content-type", "application/json")
                            .body(Body::from(
                                json!({"error": {
                                    "code": "blocked",
                                    "message": "Key A is blocked.",
                                    "retryable": false,
                                }})
                                .to_string(),
                            ))
                            .unwrap();
                    }
                    Response::builder()
                        .status(StatusCode::SERVICE_UNAVAILABLE)
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({"error": {
                                "code": "service_paused",
                                "message": "Key B paused.",
                                "retryable": false,
                            }})
                            .to_string(),
                        ))
                        .unwrap()
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let root = tempfile::tempdir().unwrap();
    let config_path = root.path().join("config.toml");
    let core = core_in(root.path(), config_with(Vec::new()), None);
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let secrets = Arc::new(StagedColdStartSecrets {
        core: core.clone(),
        values: Mutex::new(std::collections::BTreeMap::new()),
        hold_first_pinned_read: AtomicBool::new(false),
        entered: entered.clone(),
        release: release.clone(),
    });
    let patch_provider = |token: &str| {
        json!({
            "providers": [{
                "id": "keyed",
                "name": "Keyed",
                "api": "responses",
                "baseUrl": base_url,
                "credential": format!("token:{token}"),
            }]
        })
    };

    crate::config::patch_at_keeping_keys_in(
        &core,
        secrets.clone(),
        &config_path,
        patch_provider("key-a"),
    )
    .unwrap();
    let account = crate::api_keys::account_for(&config_path, "keyed");
    let scope_key = session_scope_key(&account);
    let epoch_a = core.state.catalog.current_epoch(&scope_key);

    let route = Route {
        provider: core.state.config.lock().providers[0].clone(),
        model: "m".into(),
        owned_by: None,
        dialect: river_pilot_harness::dialect::Dialect::default(),
        listing_prefers_search_tool: false,
    };
    let client_a = RoutedClient::new(core.clone());
    secrets.hold_first_pinned_read.store(true, Ordering::SeqCst);
    let delayed = std::thread::spawn(move || client_a.client_for(route, "keyed/m").unwrap());
    entered.wait();

    crate::config::patch_at_keeping_keys_in(
        &core,
        secrets.clone(),
        &config_path,
        patch_provider("key-b"),
    )
    .unwrap();
    let (epoch_b, gate_b) = core.state.catalog.account_epoch_and_backoff(&scope_key);
    assert_eq!(epoch_b, epoch_a + 1);
    let client_b = RoutedClient::new(core.clone());
    let _ = turn(&client_b, "keyed/m").await.unwrap_err();
    assert!(gate_b.is_paused());
    assert_eq!(core.state.notices.lock().len(), 1);
    assert_eq!(
        core.state.notices.lock()[0].title,
        "Keyed inference is paused"
    );

    release.wait();
    let resolved_a = delayed.join().unwrap();
    assert_eq!(resolved_a.epoch, epoch_a);
    let (cur_epoch, cur_gate) = core.state.catalog.account_epoch_and_backoff(&scope_key);
    assert_eq!(cur_epoch, epoch_b);
    assert!(Arc::ptr_eq(&cur_gate, &gate_b));
    assert!(cur_gate.is_paused());

    let (sink, _rx) = mpsc::channel(8);
    let req = Request {
        model: "m".into(),
        instructions: String::new(),
        input: vec![river_pilot_harness::Item::user_text("hi")],
        tools: vec![],
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    let err = resolved_a.client.stream(&req, sink).await.unwrap_err();
    assert!(
        format!("{err:#}").contains("sign-in changed"),
        "cold-start stale client must stop at EpochSession without sending key A: {err:#}"
    );
    assert_eq!(key_a_hits.load(Ordering::SeqCst), 0);
    assert_eq!(core.state.notices.lock().len(), 1);
    assert_eq!(
        core.state.notices.lock()[0].title,
        "Keyed inference is paused"
    );
}

#[tokio::test]
async fn explicit_epoch_sign_out_clears_cards_and_late_refusal_does_not_restore_one() {
    use tokio::sync::Notify;

    let all = Coexisting::new(false).await;
    let account = all.hosted.preset.sign_in.clone();
    let session = all.core.state.sign_ins.get(&account).unwrap();
    let scope_key = session_scope_key(&account);
    let notice_tag = status_notice_account_for(&account);

    crate::errors::show(
        &all.core,
        crate::errors::Notice {
            open_providers: true,
            account: Some(notice_tag.clone()),
            ..crate::errors::Notice::new("Hosted inference is paused", "Paused.")
        },
    );
    assert_eq!(all.core.state.notices.lock().len(), 1);

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let app = axum::Router::new().route(
        "/v1/responses",
        axum::routing::post({
            let entered = entered.clone();
            let release = release.clone();
            move || {
                let entered = entered.clone();
                let release = release.clone();
                async move {
                    entered.notify_one();
                    release.notified().await;
                    axum::response::Response::builder()
                        .status(axum::http::StatusCode::FORBIDDEN)
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(
                            json!({"error": {
                                "code": "blocked",
                                "message": "Late refusal after sign-out.",
                                "retryable": false,
                            }})
                            .to_string(),
                        ))
                        .unwrap()
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slow_url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    {
        let mut config = all.core.state.config.lock();
        for p in &mut config.providers {
            if p.account() == Some(account.as_str()) {
                p.base_url = slow_url.clone();
            }
        }
    }

    let epoch_before = all.core.state.catalog.current_epoch(&scope_key);
    let client = RoutedClient::new(all.core.clone());
    let model = all.hosted_model();
    let in_flight = tokio::spawn(async move { turn(&client, &model).await });
    entered.notified().await;

    session.sign_out().await.unwrap();
    assert!(all.core.state.catalog.current_epoch(&scope_key) > epoch_before);
    assert!(
        all.core.state.notices.lock().is_empty(),
        "sign-out must clear existing status notice immediately"
    );

    release.notify_one();
    let err = in_flight.await.unwrap().unwrap_err();
    assert!(matches!(
        err.downcast_ref::<RequestError>(),
        Some(RequestError::Refused { code, .. }) if code == "blocked"
    ));
    assert!(
        all.core.state.notices.lock().is_empty(),
        "late refusal finishing after sign-out must not restore a status card"
    );
}

#[tokio::test]
async fn explicit_epoch_api_key_a_b_a_revert_and_recovery_work_cleanly() {
    use axum::{
        Router,
        body::Body,
        http::{HeaderMap, StatusCode},
        response::Response,
        routing::post,
    };
    use std::sync::atomic::{AtomicBool, Ordering};

    struct MemorySecrets(Mutex<std::collections::BTreeMap<String, String>>);
    impl crate::api_keys::Secrets for MemorySecrets {
        fn save(&self, account: &str, key: &str) -> Result<()> {
            self.0.lock().insert(account.to_owned(), key.to_owned());
            Ok(())
        }
        fn read(&self, account: &str) -> Result<String> {
            self.0
                .lock()
                .get(account)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("missing key"))
        }
        fn delete(&self, account: &str) -> Result<()> {
            self.0.lock().remove(account);
            Ok(())
        }
    }

    let key_a_unblocked = Arc::new(AtomicBool::new(false));
    let app = Router::new().route(
        "/v1/responses",
        post({
            let key_a_unblocked = key_a_unblocked.clone();
            move |headers: HeaderMap| {
                let key_a_unblocked = key_a_unblocked.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == "Bearer key-b"
                        || (auth == "Bearer key-a" && !key_a_unblocked.load(Ordering::SeqCst))
                    {
                        return Response::builder()
                            .status(StatusCode::FORBIDDEN)
                            .header("content-type", "application/json")
                            .body(Body::from(
                                json!({"error": {
                                    "code": "blocked",
                                    "message": format!("{auth} blocked."),
                                    "retryable": false,
                                }})
                                .to_string(),
                            ))
                            .unwrap();
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(Body::from(concat!(
                            "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"id\":\"m1\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}}\n\n",
                            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"m1\",\"usage\":{\"total_tokens\":1}}}\n\n"
                        )))
                        .unwrap()
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let root = tempfile::tempdir().unwrap();
    let config_path = root.path().join("config.toml");
    let secrets = Arc::new(MemorySecrets(Mutex::new(std::collections::BTreeMap::new())));
    let core = core_in(root.path(), config_with(Vec::new()), None);
    let patch_provider = |token: &str| {
        json!({
            "providers": [{
                "id": "keyed",
                "name": "Keyed",
                "api": "responses",
                "baseUrl": base_url,
                "credential": format!("token:{token}"),
            }]
        })
    };

    crate::config::patch_at_keeping_keys_in(
        &core,
        secrets.clone(),
        &config_path,
        patch_provider("key-a"),
    )
    .unwrap();
    let account = crate::api_keys::account_for(&config_path, "keyed");
    let scope_key = session_scope_key(&account);
    let epoch_1 = core.state.catalog.current_epoch(&scope_key);
    let client = RoutedClient::new(core.clone());
    let _ = turn(&client, "keyed/m").await.unwrap_err();
    assert_eq!(core.state.notices.lock().len(), 1);
    assert!(
        core.state.notices.lock()[0]
            .text
            .contains("Bearer key-a blocked.")
    );

    crate::config::patch_at_keeping_keys_in(
        &core,
        secrets.clone(),
        &config_path,
        patch_provider("key-b"),
    )
    .unwrap();
    let epoch_2 = core.state.catalog.current_epoch(&scope_key);
    assert_eq!(epoch_2, epoch_1 + 1);
    assert!(core.state.notices.lock().is_empty());
    let _ = turn(&client, "keyed/m").await.unwrap_err();
    assert_eq!(core.state.notices.lock().len(), 1);
    assert!(
        core.state.notices.lock()[0]
            .text
            .contains("Bearer key-b blocked.")
    );

    crate::config::patch_at_keeping_keys_in(
        &core,
        secrets.clone(),
        &config_path,
        patch_provider("key-a"),
    )
    .unwrap();
    let epoch_3 = core.state.catalog.current_epoch(&scope_key);
    assert_eq!(epoch_3, epoch_2 + 1);
    assert!(core.state.notices.lock().is_empty());

    let _ = turn(&client, "keyed/m").await.unwrap_err();
    assert_eq!(core.state.notices.lock().len(), 1);
    key_a_unblocked.store(true, Ordering::SeqCst);
    turn(&client, "keyed/m").await.unwrap();
    assert!(
        core.state.notices.lock().is_empty(),
        "reverted key A must still auto-withdraw its status card on recovery"
    );
}

#[tokio::test]
async fn pinned_epoch_session_preserves_conversation_headers_and_rejected() {
    use axum::{Router, body::Body, http::HeaderMap, response::Response, routing::post};

    struct HeaderPinnedAuth;
    impl SessionAuth for HeaderPinnedAuth {
        fn credentials<'a>(
            &'a self,
            _rejected: Option<&'a str>,
        ) -> BoxFuture<'a, Result<river_pilot_harness::SessionCredentials>> {
            Box::pin(async {
                Ok(river_pilot_harness::SessionCredentials {
                    access_token: "tok".into(),
                    headers: Vec::new(),
                })
            })
        }
        fn conversation_headers(&self, key: &str) -> Vec<(String, String)> {
            vec![
                ("session-id".to_owned(), key.to_owned()),
                ("thread-id".to_owned(), key.to_owned()),
            ]
        }
    }

    struct PinningHeaderAccount;
    impl SessionAuth for PinningHeaderAccount {
        fn credentials<'a>(
            &'a self,
            rejected: Option<&'a str>,
        ) -> BoxFuture<'a, Result<river_pilot_harness::SessionCredentials>> {
            HeaderPinnedAuth.credentials(rejected)
        }
        fn conversation_headers(&self, key: &str) -> Vec<(String, String)> {
            HeaderPinnedAuth.conversation_headers(key)
        }
    }
    impl Account for PinningHeaderAccount {
        fn ready(&self) -> bool {
            true
        }
        fn signed_in(&self) -> bool {
            true
        }
        fn label(&self) -> String {
            "Pinning".into()
        }
        fn pins(&self) -> bool {
            true
        }
        fn pinned(self: Arc<Self>) -> Option<(Arc<dyn SessionAuth>, String)> {
            Some((Arc::new(HeaderPinnedAuth), "1:acct".into()))
        }
    }

    let seen_headers = Arc::new(Mutex::new(Vec::<(Option<String>, Option<String>)>::new()));
    let app = Router::new().route(
        "/v1/responses",
        post({
            let seen_headers = seen_headers.clone();
            move |headers: HeaderMap| {
                let seen_headers = seen_headers.clone();
                async move {
                    let s = headers
                        .get("session-id")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let t = headers
                        .get("thread-id")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    seen_headers.lock().push((s, t));
                    Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(Body::from(concat!(
                            "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"id\":\"m1\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}}\n\n",
                            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"m1\",\"usage\":{\"total_tokens\":1}}}\n\n"
                        )))
                        .unwrap()
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut provider = Provider::new(
        "pinned-hdr",
        Api::Responses,
        base_url,
        Credential::Session("pinned-hdr".into()),
    );
    provider.name = "Pinning".into();
    let (_root, core) = core_with(config_with(vec![provider]), None);
    core.state
        .catalog
        .accounts
        .register("pinned-hdr", Arc::new(PinningHeaderAccount));
    let client = RoutedClient::new(core.clone());

    let (sink, _rx) = mpsc::channel(16);
    let req = Request {
        model: "pinned-hdr/m".into(),
        instructions: String::new(),
        input: vec![river_pilot_harness::Item::user_text("hi")],
        tools: vec![],
        effort: None,
        thread: Some("thread-cache-key".into()),
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    client.stream(&req, sink).await.unwrap();
    assert_eq!(
        seen_headers.lock().as_slice(),
        &[(
            Some("thread-cache-key".to_owned()),
            Some("thread-cache-key".to_owned()),
        )],
        "EpochSession wrapping account.pinned() must preserve session-id/thread-id routing headers"
    );

    // Also verify ChatGPT's real `PinnedAuth` preserves `session-id` / `thread-id`
    // headers when built with `river_pilot_chatgpt_sign_in`.
    #[cfg(river_pilot_chatgpt_sign_in)]
    {
        core.state
            .chatgpt
            .replace_test_account("acct-1", "chatgpt-token");
        let pinned = Account::pinned(core.state.chatgpt.clone()).expect("pinned chatgpt auth");
        assert_eq!(
            pinned.0.conversation_headers("k1"),
            vec![
                ("session-id".to_owned(), "k1".to_owned()),
                ("thread-id".to_owned(), "k1".to_owned()),
            ]
        );
    }
}

#[tokio::test]
async fn explicit_epoch_monotonic_source_revision_ignores_out_of_order_callback() {
    let (_root, core) = core_with(config_with(Vec::new()), None);
    let account = "oauth-test";
    let scope_key = session_scope_key(account);
    let notice_tag = status_notice_account_for(account);

    // Advance account to generation 2 and seed an active pause gate + status card.
    sync_session_source(&core, account, || SourceRevision {
        generation: 2,
        signed_in: true,
        requires_reauth: false,
        blocked: false,
        account_id: Some("acct-2".into()),
    });
    let (epoch_2, gate_2) = core.state.catalog.account_epoch_and_backoff(&scope_key);
    let pause_gen = gate_2.record_paused("Active pause on gen 2.".into());
    show_status_notice_for_epoch(
        &core,
        &scope_key,
        epoch_2,
        Some((&gate_2, Some(pause_gen))),
        crate::errors::Notice {
            open_providers: true,
            account: Some(notice_tag.clone()),
            ..crate::errors::Notice::new("Hosted inference is paused", "Active pause on gen 2.")
        },
    );
    assert_eq!(core.state.notices.lock().len(), 1);

    // Delayed out-of-order callback carrying generation 1 (older than 2) must
    // be ignored: epoch, active gate, and status card all stay intact.
    sync_session_source(&core, account, || SourceRevision {
        generation: 1,
        signed_in: true,
        requires_reauth: false,
        blocked: false,
        account_id: Some("acct-1".into()),
    });
    let (epoch_after_stale, gate_after_stale) =
        core.state.catalog.account_epoch_and_backoff(&scope_key);
    assert_eq!(epoch_after_stale, epoch_2);
    assert!(Arc::ptr_eq(&gate_after_stale, &gate_2));
    assert!(gate_after_stale.is_paused());
    assert_eq!(core.state.notices.lock().len(), 1);

    // Duplicate callback with the same generation & state is also a no-op.
    sync_session_source(&core, account, || SourceRevision {
        generation: 2,
        signed_in: true,
        requires_reauth: false,
        blocked: false,
        account_id: Some("acct-2".into()),
    });
    let (epoch_after_dup, gate_after_dup) =
        core.state.catalog.account_epoch_and_backoff(&scope_key);
    assert_eq!(epoch_after_dup, epoch_2);
    assert!(Arc::ptr_eq(&gate_after_dup, &gate_2));
    assert_eq!(core.state.notices.lock().len(), 1);

    // Same-generation `requires_reauth` transition still advances epoch & resets state.
    sync_session_source(&core, account, || SourceRevision {
        generation: 2,
        signed_in: true,
        requires_reauth: true,
        blocked: false,
        account_id: Some("acct-2".into()),
    });
    let (epoch_after_reauth, gate_after_reauth) =
        core.state.catalog.account_epoch_and_backoff(&scope_key);
    assert_eq!(epoch_after_reauth, epoch_2 + 1);
    assert!(!Arc::ptr_eq(&gate_after_reauth, &gate_2));
    assert!(core.state.notices.lock().is_empty());
}

#[tokio::test]
async fn explicit_epoch_standalone_route_re_resolves_before_binding_new_epoch() {
    use axum::{Router, body::Body, http::StatusCode, response::Response, routing::post};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hits_a = Arc::new(AtomicUsize::new(0));
    let app_a = Router::new().route(
        "/v1/responses",
        post({
            let hits_a = hits_a.clone();
            move || {
                let hits_a = hits_a.clone();
                async move {
                    hits_a.fetch_add(1, Ordering::SeqCst);
                    Response::builder()
                        .status(StatusCode::SERVICE_UNAVAILABLE)
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({"error": {
                                "code": "service_paused",
                                "message": "Endpoint A paused.",
                                "retryable": false,
                            }})
                            .to_string(),
                        ))
                        .unwrap()
                }
            }
        }),
    );
    let listener_a = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url_a = format!("http://{}/v1", listener_a.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener_a, app_a).await.unwrap() });
    let server_b = ModelServer::serving(&[("m", "openai")]).await;

    let root = tempfile::tempdir().unwrap();
    let config_path = root.path().join("config.toml");
    let mut provider_a = Provider::new("custom", Api::Responses, url_a.clone(), Credential::None);
    provider_a.name = "Custom".into();
    let core = core_in(root.path(), config_with(vec![provider_a.clone()]), None);
    let stale_route_a = Route {
        provider: provider_a,
        model: "m".into(),
        owned_by: None,
        dialect: river_pilot_harness::dialect::Dialect::default(),
        listing_prefers_search_tool: false,
    };

    // Endpoint changes from A to B in settings BEFORE `client_for` runs on the
    // stale route captured for A.
    crate::config::patch_at(
        &core,
        &config_path,
        json!({
            "providers": [{
                "id": "custom",
                "name": "Custom",
                "api": "responses",
                "baseUrl": server_b.base_url,
                "credential": "none",
            }]
        }),
    )
    .unwrap();
    let (epoch_b, gate_b) = core
        .state
        .catalog
        .account_epoch_and_backoff("provider:custom");

    // `client_for` must detect the stale standalone route, re-resolve it to
    // live endpoint B, and bind B (never A) to `epoch_b` / `gate_b`.
    let client = RoutedClient::new(core.clone());
    let resolved = client.client_for(stale_route_a, "custom/m").unwrap();
    assert_eq!(resolved.route.provider.base_url, server_b.base_url);
    assert_eq!(resolved.epoch, epoch_b);
    assert!(Arc::ptr_eq(&resolved.backoff, &gate_b));

    let (sink, _rx) = mpsc::channel(16);
    let req = Request {
        model: "m".into(),
        instructions: String::new(),
        input: vec![river_pilot_harness::Item::user_text("hi")],
        tools: vec![],
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    resolved.client.stream(&req, sink).await.unwrap();
    assert_eq!(
        hits_a.load(Ordering::SeqCst),
        0,
        "stale standalone route must never hit the replaced endpoint A"
    );
    assert!(!gate_b.is_paused());
    assert!(core.state.notices.lock().is_empty());
}

#[tokio::test]
async fn explicit_epoch_recovered_refusal_does_not_publish_late_card() {
    let (_root, core) = core_with(config_with(Vec::new()), None);
    let scope_key = session_scope_key("hosted");
    let notice_tag = status_notice_account_for("hosted");
    let (epoch, backoff) = core.state.catalog.account_epoch_and_backoff(&scope_key);

    // 1. Request A records a refusal (`blocked`) on `backoff`, obtaining `refusal_gen_a`.
    let refusal_gen_a = backoff.record_refusal();
    assert!(backoff.is_refusal_current(refusal_gen_a));

    // 2. Before Request A reaches `show_status_notice_for_epoch`, Request B starts
    //    in the new backoff generation and succeeds, clearing the refusal.
    let gen_after_refusal = match backoff.before_attempt("m") {
        river_pilot_harness::responses::Gate::Proceed { generation } => generation,
        other => panic!("expected Gate::Proceed after refusal, got {other:?}"),
    };
    backoff.record_success("m", gen_after_refusal);
    assert!(!backoff.has_unrecovered_refusal());
    assert!(!backoff.is_refusal_current(refusal_gen_a));

    // 3. Request A now attempts to publish its late refusal card under the same
    //    epoch: must be suppressed because `refusal_gen_a` already recovered.
    show_status_notice_for_epoch(
        &core,
        &scope_key,
        epoch,
        Some((&backoff, Some(refusal_gen_a))),
        crate::errors::Notice {
            open_providers: true,
            account: Some(notice_tag.clone()),
            ..crate::errors::Notice::new("Your Hosted account is blocked", "Blocked.")
        },
    );
    assert!(
        core.state.notices.lock().is_empty(),
        "late refusal finishing after a newer request already recovered must not publish a card"
    );

    // 4. Request C now hits `service_paused` (`refusal_gen_c > refusal_gen_a`)
    //    and publishes its pause card. Even though `has_unrecovered_refusal()`
    //    is true again, Request A's superseded `refusal_gen_a` must NOT
    //    overwrite Request C's newer pause card.
    let refusal_gen_c = backoff.record_paused("Paused.".into());
    assert!(refusal_gen_c > refusal_gen_a);
    show_status_notice_for_epoch(
        &core,
        &scope_key,
        epoch,
        Some((&backoff, Some(refusal_gen_c))),
        crate::errors::Notice {
            open_providers: true,
            account: Some(notice_tag.clone()),
            ..crate::errors::Notice::new("Hosted inference is paused", "Paused.")
        },
    );
    show_status_notice_for_epoch(
        &core,
        &scope_key,
        epoch,
        Some((&backoff, Some(refusal_gen_a))),
        crate::errors::Notice {
            open_providers: true,
            account: Some(notice_tag.clone()),
            ..crate::errors::Notice::new("Your Hosted account is blocked", "Obsolete blocked.")
        },
    );
    let notices = core.state.notices.lock().clone();
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].title, "Hosted inference is paused",
        "superseded refusal generation must never overwrite a newer pause card"
    );

    // 5. Conversely, if a newer refusal (`blocked`, `refusal_gen_d`) arrives
    //    while `refusal_gen_c`'s pause cooldown is still cached, gated callers
    //    observe `paused_generation == refusal_gen_c` (NOT `refusal_gen_d`) so
    //    the older cached pause cannot overwrite the newer blocked card.
    let refusal_gen_d = backoff.record_refusal();
    assert!(refusal_gen_d > refusal_gen_c);
    show_status_notice_for_epoch(
        &core,
        &scope_key,
        epoch,
        Some((&backoff, Some(refusal_gen_d))),
        crate::errors::Notice {
            open_providers: true,
            account: Some(notice_tag.clone()),
            ..crate::errors::Notice::new("Your Hosted account is blocked", "Newer blocked.")
        },
    );
    let cached_pause_gen = match backoff.before_attempt("m") {
        river_pilot_harness::responses::Gate::Paused {
            refusal_generation, ..
        } => refusal_generation,
        other => panic!("expected cached Gate::Paused, got {other:?}"),
    };
    assert_eq!(cached_pause_gen, refusal_gen_c);
    show_status_notice_for_epoch(
        &core,
        &scope_key,
        epoch,
        Some((&backoff, Some(cached_pause_gen))),
        crate::errors::Notice {
            open_providers: true,
            account: Some(notice_tag.clone()),
            ..crate::errors::Notice::new("Hosted inference is paused", "Stale cached pause.")
        },
    );
    let notices = core.state.notices.lock().clone();
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].title, "Your Hosted account is blocked",
        "cached pause from earlier generation must not overwrite a newer blocked notice"
    );

    // 6. Subsequent recovery clears the active card cleanly.
    backoff.record_success("m", gen_after_refusal + 2);
    withdraw_status_notice_for_epoch(&core, &scope_key, epoch, &notice_tag, &backoff);
    assert!(core.state.notices.lock().is_empty());
}

#[tokio::test]
async fn explicit_epoch_saved_key_base_url_edit_resets_gate_and_re_resolves_stale_route() {
    use axum::{Router, body::Body, http::StatusCode, response::Response, routing::post};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MemorySecrets(Mutex<std::collections::BTreeMap<String, String>>);
    impl crate::api_keys::Secrets for MemorySecrets {
        fn save(&self, account: &str, key: &str) -> Result<()> {
            self.0.lock().insert(account.to_owned(), key.to_owned());
            Ok(())
        }
        fn read(&self, account: &str) -> Result<String> {
            self.0
                .lock()
                .get(account)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("missing key"))
        }
        fn delete(&self, account: &str) -> Result<()> {
            self.0.lock().remove(account);
            Ok(())
        }
    }

    let hits_a = Arc::new(AtomicUsize::new(0));
    let app_a = Router::new().route(
        "/v1/responses",
        post({
            let hits_a = hits_a.clone();
            move || {
                let hits_a = hits_a.clone();
                async move {
                    hits_a.fetch_add(1, Ordering::SeqCst);
                    Response::builder()
                        .status(StatusCode::SERVICE_UNAVAILABLE)
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({"error": {
                                "code": "service_paused",
                                "message": "Saved-key endpoint A paused.",
                                "retryable": false,
                            }})
                            .to_string(),
                        ))
                        .unwrap()
                }
            }
        }),
    );
    let listener_a = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url_a = format!("http://{}/v1", listener_a.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener_a, app_a).await.unwrap() });
    let server_b = ModelServer::serving(&[("m", "openai")]).await;

    let root = tempfile::tempdir().unwrap();
    let config_path = root.path().join("config.toml");
    let secrets = Arc::new(MemorySecrets(Mutex::new(std::collections::BTreeMap::new())));
    let core = core_in(root.path(), config_with(Vec::new()), None);

    // 1. Configure saved-key provider pointing at endpoint A and hit `service_paused`.
    crate::config::patch_at_keeping_keys_in(
        &core,
        secrets.clone(),
        &config_path,
        json!({
            "providers": [{
                "id": "keyed",
                "name": "Keyed",
                "api": "responses",
                "baseUrl": url_a,
                "credential": "token:secret-key",
            }]
        }),
    )
    .unwrap();
    let account = crate::api_keys::account_for(&config_path, "keyed");
    let scope_key = session_scope_key(&account);
    let epoch_a = core.state.catalog.current_epoch(&scope_key);
    let client = RoutedClient::new(core.clone());
    let _ = turn(&client, "keyed/m").await.unwrap_err();
    assert_eq!(hits_a.load(Ordering::SeqCst), 1);
    assert_eq!(core.state.notices.lock().len(), 1);

    // Capture a stale route still pointing at endpoint A before editing Base URL.
    let stale_route_a = Route {
        provider: core.state.config.lock().providers[0].clone(),
        model: "m".into(),
        owned_by: None,
        dialect: river_pilot_harness::dialect::Dialect::default(),
        listing_prefers_search_tool: false,
    };

    // 2. Edit ONLY `baseUrl` to working endpoint B (keeping existing `session:` handle).
    crate::config::patch_at_keeping_keys_in(
        &core,
        secrets.clone(),
        &config_path,
        json!({
            "providers": [{
                "id": "keyed",
                "name": "Keyed",
                "api": "responses",
                "baseUrl": server_b.base_url,
                "credential": format!("session:{account}"),
            }]
        }),
    )
    .unwrap();
    let (epoch_b, gate_b) = core.state.catalog.account_epoch_and_backoff(&scope_key);
    assert_eq!(
        epoch_b,
        epoch_a + 1,
        "editing only Base URL of a saved-key provider must bump its explicit epoch"
    );
    assert!(!gate_b.is_paused());
    assert!(
        core.state.notices.lock().is_empty(),
        "editing Base URL must clear endpoint A's pause card"
    );

    // 3. Passing the stale route for endpoint A into `client_for` must re-resolve
    //    to live endpoint B and bind B (never A) to `epoch_b` / `gate_b`.
    let resolved = client.client_for(stale_route_a, "keyed/m").unwrap();
    assert_eq!(resolved.route.provider.base_url, server_b.base_url);
    assert_eq!(resolved.epoch, epoch_b);
    assert!(Arc::ptr_eq(&resolved.backoff, &gate_b));
    let (sink, _rx) = mpsc::channel(16);
    let req = Request {
        model: "m".into(),
        instructions: String::new(),
        input: vec![river_pilot_harness::Item::user_text("hi")],
        tools: vec![],
        effort: None,
        thread: None,
        tools_read_only: false,
        force_tools_none: false,
        web_search: None,
    };
    resolved.client.stream(&req, sink).await.unwrap();
    assert_eq!(
        hits_a.load(Ordering::SeqCst),
        1,
        "stale saved-key route must never send a second request to endpoint A"
    );
    assert!(!gate_b.is_paused());
    assert!(core.state.notices.lock().is_empty());
}

#[tokio::test]
async fn explicit_epoch_rejected_or_failed_patch_preserves_or_invalidates_secrets_cleanly() {
    struct MemorySecrets(Mutex<std::collections::BTreeMap<String, String>>);
    impl crate::api_keys::Secrets for MemorySecrets {
        fn save(&self, account: &str, key: &str) -> Result<()> {
            self.0.lock().insert(account.to_owned(), key.to_owned());
            Ok(())
        }
        fn read(&self, account: &str) -> Result<String> {
            self.0
                .lock()
                .get(account)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("missing key"))
        }
        fn delete(&self, account: &str) -> Result<()> {
            self.0.lock().remove(account);
            Ok(())
        }
    }

    let root = tempfile::tempdir().unwrap();
    let config_path = root.path().join("config.toml");
    let secrets = Arc::new(MemorySecrets(Mutex::new(std::collections::BTreeMap::new())));
    let mut core = core_in(root.path(), config_with(Vec::new()), None);
    #[derive(Default)]
    struct Updates(Mutex<Vec<Value>>);
    impl Events for Updates {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            if name == "river-pilot-config" {
                self.0.lock().push(payload);
            }
            Ok(())
        }
    }
    let updates = Arc::new(Updates::default());
    core.events = updates.clone();

    // Seed valid key A.
    crate::config::patch_at_keeping_keys_in(
        &core,
        secrets.clone(),
        &config_path,
        json!({
            "providers": [{
                "id": "keyed",
                "name": "Keyed",
                "api": "responses",
                "baseUrl": "http://127.0.0.1:1/v1",
                "credential": "token:key-a",
            }]
        }),
    )
    .unwrap();
    let account = crate::api_keys::account_for(&config_path, "keyed");
    let scope_key = session_scope_key(&account);
    let epoch_a = core.state.catalog.current_epoch(&scope_key);

    // 1. Key replacement bundled with a rejected config patch (invalid provider
    //    API name) fails validation BEFORE touching `secrets`, keeping key A
    //    and `epoch_a` intact (no split state).
    let err = crate::config::patch_at_keeping_keys_in(
        &core,
        secrets.clone(),
        &config_path,
        json!({
            "providers": [{
                "id": "keyed",
                "name": "Keyed",
                "api": "not-a-real-api",
                "baseUrl": "http://127.0.0.1:1/v1",
                "credential": "token:key-b",
            }]
        }),
    )
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("config patch rejected"),
        "{err:#}"
    );
    assert_eq!(
        crate::api_keys::Secrets::read(&*secrets, &account).unwrap(),
        "key-a",
        "rejected config patch must not mutate the secret store"
    );
    assert_eq!(core.state.catalog.current_epoch(&scope_key), epoch_a);

    // 2. Partial failure AFTER secret persistence: if `replace_file` fails
    //    because the parent directory is read-only after key B is saved to
    //    `secrets`, `patch_at_keeping_keys_in` must still invalidate the
    //    mutated account's epoch so stale key-A clients cannot share a gate
    //    with key-B.
    use std::os::unix::fs::PermissionsExt as _;
    let readonly_dir = tempfile::tempdir().unwrap();
    let readonly_cfg = readonly_dir.path().join("config.toml");
    crate::config::patch_at_keeping_keys_in(
        &core,
        secrets.clone(),
        &readonly_cfg,
        json!({
            "providers": [{
                "id": "keyed",
                "name": "Keyed",
                "api": "responses",
                "baseUrl": "http://127.0.0.1:1/v1",
                "credential": "token:key-a",
            }]
        }),
    )
    .unwrap();
    let ro_account = crate::api_keys::account_for(&readonly_cfg, "keyed");
    let ro_scope = session_scope_key(&ro_account);
    let ro_epoch_before = core.state.catalog.current_epoch(&ro_scope);
    let before = updates.0.lock().last().unwrap().clone();
    fs_err::set_permissions(readonly_dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let io_err = crate::config::patch_at_keeping_keys_in(
        &core,
        secrets.clone(),
        &readonly_cfg,
        json!({
            "providers": [{
                "id": "keyed",
                "name": "Rejected edit",
                "api": "responses",
                "baseUrl": "http://127.0.0.1:1/v1",
                "credential": "token:key-b",
            }]
        }),
    );
    fs_err::set_permissions(readonly_dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        io_err.is_err(),
        "expected replace_file to fail on read-only dir"
    );
    let applied = updates.0.lock().last().unwrap().clone();
    assert_eq!(applied["providers"][0]["name"], "Keyed");
    assert_ne!(
        applied["providers"][0]["tokenId"],
        before["providers"][0]["tokenId"]
    );
    assert_eq!(
        crate::api_keys::Secrets::read(&*secrets, &ro_account).unwrap(),
        "key-b"
    );
    assert_eq!(
        core.state.catalog.current_epoch(&ro_scope),
        ro_epoch_before + 1,
        "partial failure after saving key B must still bump the account's explicit epoch"
    );

    // 3. Secret-store write that mutates the key before returning an error
    //    (e.g. Linux directory fsync failure after atomic file rename) must
    //    still invalidate the account's explicit epoch.
    struct WriteThenFailSecrets(Mutex<std::collections::BTreeMap<String, String>>);
    impl crate::api_keys::Secrets for WriteThenFailSecrets {
        fn save(&self, account: &str, key: &str) -> Result<()> {
            self.0.lock().insert(account.to_owned(), key.to_owned());
            anyhow::bail!("simulated fsync error after committing key");
        }
        fn read(&self, account: &str) -> Result<String> {
            self.0
                .lock()
                .get(account)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("missing key"))
        }
        fn delete(&self, account: &str) -> Result<()> {
            self.0.lock().remove(account);
            Ok(())
        }
    }
    let fail_secrets = Arc::new(WriteThenFailSecrets(Mutex::new(
        std::collections::BTreeMap::new(),
    )));
    let epoch_before_save_err = core.state.catalog.current_epoch(&scope_key);
    let save_err = crate::config::patch_at_keeping_keys_in(
        &core,
        fail_secrets.clone(),
        &config_path,
        json!({
            "providers": [{
                "id": "keyed",
                "name": "Keyed",
                "api": "responses",
                "baseUrl": "http://127.0.0.1:1/v1",
                "credential": "token:key-c",
            }]
        }),
    );
    assert!(save_err.is_err());
    assert_eq!(
        crate::api_keys::Secrets::read(&*fail_secrets, &account).unwrap(),
        "key-c"
    );
    assert_eq!(
        core.state.catalog.current_epoch(&scope_key),
        epoch_before_save_err + 1,
        "failing Secrets::save that already committed a key must still invalidate epoch"
    );
}

/// `provider` with no key: one in the settings keeps its model from being
/// remembered (`InUse::of`).
fn keyless(provider: &Provider) -> Provider {
    Provider {
        credential: Credential::None,
        ..provider.clone()
    }
}

/// What new threads were on where nobody chose a model is remembered with the
/// listing, for a start at which nothing answers: the last one, while its
/// provider is set up as it was and listed it last. An earlier build's file,
/// which has none, proves none, and none is used where one was chosen.
#[tokio::test]
async fn the_model_in_use_is_remembered_with_the_listing() {
    let builtin = Config::default().default_model;
    let up = ModelServer::serving(&[("first", "x"), ("a-later", "x")]).await;
    let mut config = config_with(vec![keyless(&up.provider("own", Api::Responses))]);
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join(crate::saved_listing::FILE);
    let started = || Catalog::new(Accounts::default()).keeping_listing(file.clone());
    let last = |config: &Config| {
        let catalog = started();
        let saved = catalog.saved.lock().clone()?.1;
        let last = saved.in_use?.model;
        catalog.listed_before(config, &last).then_some(last)
    };
    let list = |config: &Config| {
        let (catalog, config) = (started(), config.clone());
        async move { crate::app::models(&config, &catalog, true).await.unwrap() }
    };
    list(&config).await;
    assert_eq!(last(&config).as_deref(), Some("own/first"));
    // An earlier build leaves its file without one, and still reads this
    // one. The next listing adds it, though it names the same models.
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved["inUse"]["model"], "own/first");
    assert_eq!(saved["version"], 1);
    saved.as_object_mut().unwrap().remove("inUse");
    std::fs::write(&file, saved.to_string()).unwrap();
    assert_eq!(last(&config), None);
    list(&config).await;
    assert_eq!(last(&config).as_deref(), Some("own/first"));
    drop(up);
    let down = started();
    crate::app::models(&config, &down, true).await.unwrap();
    assert_eq!(down.in_use(&config).await.as_deref(), Some("own/first"));
    assert_eq!(
        started().in_use(&config).await.as_deref(),
        Some("own/first")
    );

    // One that was chosen, and is not known, says nothing of another, and
    // leaves none to remember.
    let whole = std::fs::read(&file).unwrap();
    config.default_model = "chosen".into();
    config.default_model_explicit = true;
    assert_eq!(started().in_use(&config).await, None);
    assert_eq!(last(&config), None);
    std::fs::write(&file, &whole).unwrap();
    config.default_model = builtin.clone();
    config.default_model_explicit = false;

    // One its provider lists no more is forgotten, and so is one whose
    // provider is set up otherwise.
    let another = [json!({"id": "own/another"})];
    started().relist(&config, &another, &[]).await;
    assert_eq!(started().in_use(&config).await, None);
    std::fs::write(&file, whole).unwrap();
    assert_eq!(last(&config).as_deref(), Some("own/first"));
    let own = config.providers[0].clone();
    config.providers[0].models.prefixes = vec!["a-".into()];
    assert_eq!(started().in_use(&config).await, None);
    config.providers[0] = own.clone();
    assert_eq!(last(&config).as_deref(), Some("own/first"));
    // Nor with another default, though nobody chose either: an earlier
    // installer wrote this one.
    config.default_model = "gpt-5.5".into();
    assert_eq!(started().in_use(&config).await, None);
    config.default_model = builtin.clone();
    let again = started().in_use(&config).await;
    assert_eq!(again.as_deref(), Some("own/first"));
    config.providers[0].base_url = "http://127.0.0.1:9/v1".into();
    assert_eq!(started().in_use(&config).await, None);
    config.providers[0] = own;
    assert_eq!(started().in_use(&config).await, None);

    // The built-in default, by the provider that lists it.
    let served = ModelServer::serving(&[(builtin.as_str(), "x")]).await;
    config.providers = vec![keyless(&served.provider("own", Api::Responses))];
    list(&config).await;
    drop(served);
    let expected = Some(format!("own/{builtin}"));
    assert_eq!(last(&config), expected);
    assert_eq!(started().in_use(&config).await, expected);

    // New threads start on a provider that answers, though one before it
    // never has; so that is the model to remember, and by that provider,
    // though another lists one by its whole name.
    let silent = ModelServer::start("404 Not Found", "", "").await;
    let up = ModelServer::serving(&[("first", "x")]).await;
    let router = ModelServer::serving(&[("own/first", "x")]).await;
    config.providers = vec![
        keyless(&silent.provider("silent", Api::Responses)),
        keyless(&up.provider("own", Api::Responses)),
        keyless(&router.provider("router", Api::Responses)),
    ];
    list(&config).await;
    drop((up, router));
    let restarted = started();
    assert_eq!(
        restarted.in_use(&config).await.as_deref(),
        Some("own/first")
    );
}

/// A remembered model outlasts only an outage: not an answer after which it
/// is not the one, even if the same models are listed, nor its provider being
/// set up otherwise or its key replaced.
#[test]
fn a_remembered_model_outlasts_only_an_outage() {
    use crate::saved_listing::{InUse, SavedListing};
    let own = |url: &str| [Provider::new("own", Api::Responses, url, Credential::None)];
    let (here, elsewhere) = (own("http://127.0.0.1:1/v1"), own("http://127.0.0.1:2/v1"));
    let after = |previous: Option<&SavedListing>, own: &[Provider], ids: &[&str], model: &str| {
        let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
        let failed: &[&str] = if ids.is_empty() { &["own"] } else { &[] };
        SavedListing::relisted(previous, own, &ids, failed, "now".into()).using(
            InUse::of(&config_with(own.to_vec()), model.into()),
            previous,
            failed,
        )
    };
    let before = after(None, &here, &["own/a"], "own/a");
    assert_eq!(
        before.in_use,
        InUse::of(&config_with(here.to_vec()), "own/a".into())
    );
    let kept = |previous: &SavedListing, own: &[Provider], ids: &[&str]| {
        after(Some(previous), own, ids, "not listed").in_use
    };
    assert!(before.in_use.is_some());
    assert_eq!(kept(&before, &here, &[]), before.in_use);
    assert_eq!(kept(&before, &here, &["own/a"]), None);
    assert_eq!(kept(&before, &elsewhere, &[]), None);
    let path = std::path::Path::new("config.toml");
    let account = crate::api_keys::account_for(path, "own");
    let mut replaced = before.clone();
    assert!(replaced.forget_keys(path, &[account.as_str()].into()));
    assert_eq!(kept(&replaced, &here, &[]), None);
    // A key in the settings themselves could change unseen, and so could who
    // is signed in to an account; a stored key could not (`forget_keys`).
    let chatgpt = crate::oauth::CHATGPT.to_owned();
    for (credential, remembered) in [
        (Credential::Token("typed".into()), false),
        (Credential::Session(chatgpt), false),
        (Credential::Session(account), true),
    ] {
        let mut own = here.clone();
        own[0].credential = credential;
        let model = InUse::of(&config_with(own.to_vec()), "own/a".into());
        assert_eq!(model.is_some(), remembered, "{:?}", own[0].credential);
    }
}

/// In a second outage, the model new threads were on in the first counts, not
/// an older listing that names the built-in default.
#[tokio::test]
async fn a_second_outage_keeps_the_model_of_the_first() {
    let builtin = Config::default().default_model;
    let first = ModelServer::serving(&[(builtin.as_str(), "x")]).await;
    let second = ModelServer::serving(&[("other", "x")]).await;
    let config = config_with(vec![
        keyless(&first.provider("first", Api::Responses)),
        keyless(&second.provider("second", Api::Responses)),
    ]);
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join(crate::saved_listing::FILE);
    let in_use = || {
        let catalog = Catalog::new(Accounts::default()).keeping_listing(file.clone());
        let config = config.clone();
        async move { catalog.in_use(&config).await }
    };
    assert_eq!(in_use().await, Some(format!("first/{builtin}")));
    drop(first);
    assert_eq!(in_use().await.as_deref(), Some("second/other"));
    drop(second);
    assert_eq!(in_use().await.as_deref(), Some("second/other"));
}

/// Another provider with a key takes over a person's new threads in an outage
/// after a start, also with an account set up, wherever its key is kept.
#[tokio::test]
async fn another_provider_with_a_key_takes_over_in_an_outage() -> anyhow::Result<()> {
    let model = Config::default().default_model;
    for typed_key in [false, true] {
        let first = ModelServer::serving(&[(&model, "vendor")]).await;
        let second = ModelServer::serving(&[(&model, "vendor")]).await;
        let mut other = second.provider("second", Api::Responses);
        if !typed_key {
            other = keyless(&other);
        }
        let mut account = second.provider("account", Api::Responses);
        account.credential = Credential::Session(crate::oauth::CHATGPT.into());
        let own = keyless(&first.provider("first", Api::Responses));
        let config = config_with(vec![own, other, account]);
        let root = tempfile::tempdir()?;
        let core = core_in(root.path(), config.clone(), None);
        let thread = create_on_default(&core, root.path()).await?;
        assert_eq!(thread, *format!("first/{model}"));
        drop(first);
        let core = next_start(core, root.path(), &config).await?;
        let thread = create_on_default(&core, root.path()).await?;
        assert_eq!(thread, *format!("second/{model}"), "{typed_key}");
    }
    Ok(())
}

/// A new thread does not stay on a model that its provider has answered without
/// since the start, though another one hangs, so that the listing has not ended
/// and the model is still remembered.
#[tokio::test]
async fn a_new_thread_does_not_stay_on_a_model_that_is_gone() -> anyhow::Result<()> {
    let model = Config::default().default_model;
    let lists = Arc::new(Mutex::new(Some(model.clone())));
    let listed = lists.clone();
    let own = ModelServer::respond(move |_| {
        let (status, data) = match &*listed.lock() {
            Some(id) => ("200 OK", json!([{"id": id}])),
            None => ("404 Not Found", json!([])),
        };
        let body = json!({"data": data}).to_string();
        format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}",
            body.len()
        )
    })
    .await;
    let own = keyless(&own.provider("own", Api::Responses));
    let (open, gate) = tokio::sync::watch::channel(true);
    let (slow, asked, held) = gated_provider("slow", &["text-embedding-3-small"], gate).await?;
    let mut account = slow.clone();
    account.id = "account".into();
    account.credential = Credential::Session(crate::oauth::CHATGPT.into());
    let config = config_with(vec![own.clone(), keyless(&slow), account]);
    let root = tempfile::tempdir()?;
    let core = core_in(root.path(), config.clone(), None);
    let on_own = format!("own/{model}");
    assert_eq!(create_on_default(&core, root.path()).await?, on_own);
    *lists.lock() = None;
    open.send_replace(false);
    let core = next_start(core, root.path(), &config).await?;
    let catalog = &core.state.catalog;
    let over = Deadline::At(tokio::time::Instant::now() + Duration::from_millis(300));
    let start = crate::app::list_models_until(&config, catalog, ListMode::Cached, over).await?;
    assert_eq!(start["errors"].as_array().map(Vec::len), Some(2));
    assert_eq!(catalog.remembered(&config), Some(on_own));
    *lists.lock() = Some("text-embedding-3-small".into());
    let before = asked.load(std::sync::atomic::Ordering::SeqCst);
    let hangs = async {
        eventually("only the other one hangs", || {
            asked.load(std::sync::atomic::Ordering::SeqCst) > before
                && catalog.known_models(&own).is_some()
        })
        .await;
        tokio::time::pause();
        tokio::time::sleep(HANGING_WAIT).await;
        tokio::time::resume();
    };
    let (thread, ()) = tokio::join!(create_on_default(&core, root.path()), hangs);
    assert_eq!(thread?, *model);
    held.abort();
    Ok(())
}

/// What a provider listed before proves nothing once it has answered without
/// it, also to settings that are only supposed, whose listings are not kept.
#[tokio::test]
async fn a_saved_listing_proves_nothing_after_an_answer_without_the_model() {
    let lists = Arc::new(Mutex::new("chosen"));
    let listed = lists.clone();
    let up = ModelServer::respond(move |_| {
        let body = json!({"data": [{"id": *listed.lock()}]}).to_string();
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}",
            body.len()
        )
    })
    .await;
    let mut config = config_with(vec![up.provider("own", Api::Responses)]);
    config.default_model = "chosen".into();
    config.default_model_explicit = true;
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join(crate::saved_listing::FILE);
    let started = || Catalog::new(Accounts::default()).keeping_listing(file.clone());
    let model = started().in_use(&config).await;
    assert_eq!(model.as_deref(), Some("own/chosen"));
    *lists.lock() = "another";
    config.supposed = true;
    assert_eq!(started().in_use(&config).await, None);
}

/// A provider that answers and still lists the remembered model may have
/// taken its tools away, so that new threads no longer start on it: then it
/// is in no use, also to settings that are only supposed.
#[tokio::test]
async fn a_remembered_model_that_lost_its_tools_is_in_no_use() {
    let supports = Arc::new(Mutex::new("tools"));
    let listed = supports.clone();
    let up = ModelServer::respond(move |_| {
        let model = json!({"id": "some-model", "supported_parameters": [*listed.lock()]});
        let body = json!({"data": [model]}).to_string();
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}",
            body.len()
        )
    })
    .await;
    let mut config = config_with(vec![keyless(&up.provider("own", Api::Responses))]);
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join(crate::saved_listing::FILE);
    let started = || Catalog::new(Accounts::default()).keeping_listing(file.clone());
    for supposed in [false, true] {
        *supports.lock() = "tools";
        config.supposed = false;
        let model = started().in_use(&config).await;
        assert_eq!(model.as_deref(), Some("own/some-model"));
        *supports.lock() = "reasoning";
        config.supposed = supposed;
        assert_eq!(started().in_use(&config).await, None, "{supposed}");
    }
}

/// A provider that cannot be asked, as after a restart in an outage, still
/// serves a model in use that it named when it last answered. No other is
/// picked from what it named then, which says nothing of the model.
#[tokio::test]
async fn a_saved_listing_proves_a_model_in_use_and_picks_none() {
    let down = ModelServer::start("404 Not Found", "", "").await;
    let mut config = config_with(vec![down.provider("own", Api::Responses)]);
    let root = tempfile::tempdir().unwrap();
    let started = || {
        let file = root.path().join(crate::saved_listing::FILE);
        Catalog::new(Accounts::default()).keeping_listing(file)
    };
    let listed = ["a", "b"].map(|id| json!({"id": format!("own/{id}")}));
    started().relist(&config, &listed, &[]).await;

    assert!(!config.default_model_explicit);
    assert_eq!(started().in_use(&config).await, None);
    config.default_model = "a".into();
    config.default_model_explicit = true;
    let own = Some("own/a".to_owned());
    assert_eq!(started().in_use(&config).await, own);
    // A choice stands, whatever filter was set since.
    config.providers[0].models.prefixes = vec!["b".into()];
    assert_eq!(started().in_use(&config).await, own);
    // One that never answered proves nothing.
    assert_eq!(Catalog::default().in_use(&config).await, None);
}

/// A thread's send reads the thread from the reader pool, so a write that
/// holds the store does not stall it.
#[tokio::test(flavor = "multi_thread")]
async fn a_thread_send_does_not_wait_on_the_store_write_lock() -> Result<()> {
    let server = ModelServer::serving(&[("m", "vendor")]).await;
    let (_root, core) = core_with(
        config_with(vec![server.provider("own", Api::Responses)]),
        None,
    );
    let thread_id = uuid::Uuid::new_v4().to_string();
    let workspace = crate::model::Workspace {
        cwd: "/tmp".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    core.state
        .store
        .lock()
        .create(&thread_id, "Send", workspace)?;
    let client = RoutedClient::new(core.clone()).with_thread(thread_id);
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let writer = std::thread::Builder::new()
        .name("store-writer".into())
        .spawn({
            let core = core.clone();
            move || {
                let _store = core.state.store.lock();
                held_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(30)).is_ok()
            }
        })?;
    held_rx.recv()?;
    let sent = turn(&client, "own/m").await;
    let _ = release_tx.send(());
    assert!(
        writer.join().unwrap(),
        "the send waited for the store write lock"
    );
    sent
}

/// `listing_prefers_search_tool` survives both `client_for` dialect rebuilds
/// (live-provider endpoint refresh and context-window `modelId` override), and
/// best-effort lookup on a signed-out hosted-search provider never fails
/// `route()` ahead of `accounts.require_ready()`.
#[tokio::test]
async fn listing_prefers_search_tool_survives_client_for_rebuilds_and_signed_out_routing()
-> Result<()> {
    let server_a = ModelServer::respond(|_| {
        let body = json!({
            "object": "list",
            "data": [
                {"id": "opt-in", "owned_by": "openai", "prefers_search_tool": true},
                {"id": "default", "owned_by": "openai"}
            ]
        })
        .to_string();
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}",
            body.len()
        )
    })
    .await;
    let server_b = ModelServer::serving(&[("opt-in", "openai")]).await;

    // 1. Third-party custom provider: never fetches `/models` on cold route
    //    AND never honors `prefers_search_tool` even once cached.
    let mut third_party = server_a.provider("custom", Api::Responses);
    third_party.dialect.hosted_search = true;
    third_party.credential = Credential::None;

    // 2. Hosted account preset (`offer_field().is_some()`): honors the flag on
    //    endpoint A, preserves it across context-window `modelId` rebuilds, and
    //    re-resolves it (dropping A's opt-in) when endpoint A is replaced by B.
    let offer_preset = crate::provider::presets()
        .iter()
        .find(|preset| preset.model_offer_field.is_some())
        .expect("hosted account preset with model_offer_field exists");
    let mut hosted = offer_preset
        .providers
        .iter()
        .find(|p| p.api == Api::Responses)
        .expect("hosted account Responses provider")
        .clone();
    hosted.base_url = server_a.base_url.clone();
    hosted.models.url = Some(format!("{}/models", server_a.base_url));
    hosted.credential = Credential::None;
    let hosted_id = hosted.id.clone();

    let mut config = config_with(vec![third_party.clone(), hosted.clone()]);
    config.models.insert(
        format!("{hosted_id}/opt-in"),
        ModelInfo {
            context_windows: vec![200_000, 1_000_000],
            windows: [(
                "1000000".into(),
                WindowOverride {
                    model_id: Some("opt-in-long".into()),
                    header: None,
                },
            )]
            .into(),
        },
    );
    let (_root, core) = core_with(config, None);

    // Cold third-party provider triggers 0 `GET /models` calls and never gets the flag.
    let cold_tp = route(&core.state, "custom/opt-in").await?;
    assert_eq!(server_a.listings(), 0);
    assert!(!cold_tp.listing_prefers_search_tool);
    assert!(!cold_tp.dialect.prefers_search_tool);
    assert_eq!(cold_tp.owned_by, None);
    core.state.catalog.models(&third_party, false).await?;
    let warm_tp = route(&core.state, "custom/opt-in").await?;
    assert!(!warm_tp.listing_prefers_search_tool);
    assert!(!warm_tp.dialect.prefers_search_tool);

    // Hosted account preset honors `prefers_search_tool` only for flagged models.
    let default_route = route(&core.state, &format!("{hosted_id}/default")).await?;
    assert!(!default_route.listing_prefers_search_tool);
    assert!(!default_route.dialect.prefers_search_tool);

    let opt_in_route = route(&core.state, &format!("{hosted_id}/opt-in")).await?;
    assert!(opt_in_route.listing_prefers_search_tool);
    assert!(opt_in_route.dialect.prefers_search_tool);

    // Context-window `modelId` dialect rebuild on the same endpoint preserves it.
    let tiered = RoutedClient::new(core.clone())
        .with_window(1_000_000)
        .client_for(opt_in_route.clone(), &format!("{hosted_id}/opt-in"))?;
    assert!(tiered.route.listing_prefers_search_tool);
    assert!(tiered.route.dialect.prefers_search_tool);

    // Switching to replacement endpoint B (which omits `prefers_search_tool`)
    // MUST re-resolve from B's cached listing (defaulting to false) so endpoint
    // A's opt-in never leaks onto B.
    {
        let mut cfg = core.state.config.lock();
        let entry = cfg
            .providers
            .iter_mut()
            .find(|p| p.id == hosted_id)
            .unwrap();
        entry.base_url = server_b.base_url.clone();
        entry.models.url = Some(format!("{}/models", server_b.base_url));
    }
    let refreshed =
        RoutedClient::new(core.clone()).client_for(opt_in_route, &format!("{hosted_id}/opt-in"))?;
    assert_eq!(refreshed.route.provider.base_url, server_b.base_url);
    assert!(!refreshed.route.listing_prefers_search_tool);
    assert!(!refreshed.route.dialect.prefers_search_tool);

    // Signed-out hosted-search provider without saved owner_dialects still routes
    // without failing early ahead of `accounts.require_ready()`.
    let mut signed_out = hosted.clone();
    signed_out.id = "signed-out".into();
    signed_out.owner_dialects.clear();
    signed_out.credential = Credential::Session("missing-account".into());
    core.state.config.lock().providers.push(signed_out);
    let unauthed = route(&core.state, "signed-out/opt-in").await?;
    assert!(!unauthed.listing_prefers_search_tool);
    assert!(!unauthed.dialect.prefers_search_tool);
    Ok(())
}

#[tokio::test]
async fn routed_client_reasoning_replay_tracks_wire_api_dialect_owners_and_config_edits()
-> Result<()> {
    use river_pilot_harness::{
        compaction::ReasoningReplay, dialect::Dialect, item::ReasoningSource,
    };

    let mut chat_off = Provider::new(
        "deepseek",
        Api::Chat,
        "http://127.0.0.1:9",
        Credential::None,
    );
    chat_off.models.fixed = vec!["deepseek-flash".into()];

    let mut chat_on = Provider::new("chat-on", Api::Chat, "http://127.0.0.1:9", Credential::None);
    chat_on.dialect.reasoning_text = true;
    chat_on.dialect.reasoning_scope = "custom-scope".into();
    chat_on.models.fixed = vec!["reasoner".into()];

    let mut responses = Provider::new(
        "resp",
        Api::Responses,
        "http://127.0.0.1:9",
        Credential::None,
    );
    responses.models.fixed = vec!["gpt-x".into()];

    let mut messages = Provider::new(
        "claude",
        Api::Messages,
        "http://127.0.0.1:9",
        Credential::None,
    );
    messages.models.fixed = vec!["claude-x".into()];

    let mut interactions = Provider::new(
        "gemini",
        Api::Interactions,
        "http://127.0.0.1:9",
        Credential::None,
    );
    interactions.models.fixed = vec!["gemini-x".into()];

    let mut openrouter = crate::provider::preset("openrouter")
        .expect("openrouter preset")
        .providers[0]
        .clone();
    openrouter.credential = Credential::None;

    let mut gateway = Provider::new("gw", Api::Chat, "http://127.0.0.1:9", Credential::None);
    gateway.owner_dialects.insert(
        "acme".into(),
        Dialect {
            reasoning_text: true,
            ..Dialect::default()
        },
    );

    let mut config = config_with(vec![
        chat_off,
        chat_on,
        responses,
        messages,
        interactions,
        openrouter,
        gateway.clone(),
    ]);
    config.models.insert(
        "openrouter/vendor/m1".into(),
        ModelInfo {
            context_windows: vec![200_000, 1_000_000],
            windows: BTreeMap::from([(
                "1000000".into(),
                crate::config::WindowOverride {
                    header: None,
                    model_id: Some("vendor/m1:extended".into()),
                },
            )]),
        },
    );
    let (_root, core) = core_with(config, None);
    let client = RoutedClient::new(core.clone());

    // Pre-first-call (`cached == None`) resolution across all 4 wire APIs.
    assert_eq!(
        client.reasoning_replay("deepseek/deepseek-flash"),
        ReasoningReplay::Chat {
            source: ReasoningSource::scope("deepseek"),
            reasoning_text: false,
            open_router_model: None,
        }
    );
    assert_eq!(
        client.reasoning_replay("chat-on/reasoner"),
        ReasoningReplay::Chat {
            source: ReasoningSource::scope("custom-scope"),
            reasoning_text: true,
            open_router_model: None,
        }
    );
    assert_eq!(
        client.reasoning_replay("resp/gpt-x"),
        ReasoningReplay::Responses {
            source: ReasoningSource::scope("resp"),
            reasoning_text: false,
        }
    );
    assert_eq!(
        client.reasoning_replay("claude/claude-x"),
        ReasoningReplay::Messages
    );
    assert_eq!(
        client.reasoning_replay("gemini/gemini-x"),
        ReasoningReplay::Interactions
    );

    // OpenRouter preset resolves effective wire model including WindowOverride::model_id.
    assert_eq!(
        client.reasoning_replay("openrouter/vendor/m1"),
        ReasoningReplay::Chat {
            source: ReasoningSource::scope("openrouter"),
            reasoning_text: false,
            open_router_model: Some("vendor/m1".into()),
        }
    );
    let long_client = RoutedClient::new(core.clone()).with_window(1_000_000);
    assert_eq!(
        long_client.reasoning_replay("openrouter/vendor/m1"),
        ReasoningReplay::Chat {
            source: ReasoningSource::scope("openrouter"),
            reasoning_text: false,
            open_router_model: Some("vendor/m1:extended".into()),
        }
    );

    // Multi-owner provider falls back conservatively to All until owner listing is cached,
    // then resolves the owner's exact dialect without blocking on network.
    assert_eq!(client.reasoning_replay("gw/owned"), ReasoningReplay::All);
    {
        let slot = Arc::new(Slot::default());
        *slot.cached.write() = Some(CachedModels {
            loaded: Instant::now(),
            models: vec![ModelEntry {
                id: "owned".into(),
                owned_by: Some("acme".into()),
                ..ModelEntry::default()
            }],
        });
        let key = core.state.catalog.listing_key(&gateway);
        core.state.catalog.listings.lock().insert(key, slot);
    }
    assert_eq!(
        client.reasoning_replay("gw/owned"),
        ReasoningReplay::Chat {
            source: ReasoningSource::scope("gw:acme"),
            reasoning_text: true,
            open_router_model: None,
        }
    );

    // Bare model IDs resolve from fixed lists without being shadowed by uncached later
    // listings, and fall back to All when an earlier listed provider is uncached.
    assert_eq!(
        client.reasoning_replay("deepseek-flash"),
        ReasoningReplay::Chat {
            source: ReasoningSource::scope("deepseek"),
            reasoning_text: false,
            open_router_model: None,
        }
    );
    assert_eq!(client.reasoning_replay("owned"), ReasoningReplay::All);

    // Populate `cached` via `client_for`, then flip `dialect.reasoning_text` in config
    // and verify `reasoning_replay` invalidates the stale cached client immediately.
    let initial_route = route(&core.state, "deepseek/deepseek-flash").await?;
    let _ = client.client_for(initial_route, "deepseek/deepseek-flash")?;
    assert_eq!(
        client.reasoning_replay("deepseek/deepseek-flash"),
        ReasoningReplay::Chat {
            source: ReasoningSource::scope("deepseek"),
            reasoning_text: false,
            open_router_model: None,
        }
    );
    {
        let mut cfg = core.state.config.lock();
        cfg.providers
            .iter_mut()
            .find(|p| p.id == "deepseek")
            .unwrap()
            .dialect
            .reasoning_text = true;
    }
    assert_eq!(
        client.reasoning_replay("deepseek/deepseek-flash"),
        ReasoningReplay::Chat {
            source: ReasoningSource::scope("deepseek"),
            reasoning_text: true,
            open_router_model: None,
        }
    );
    Ok(())
}

#[tokio::test]
async fn routed_client_reasoning_replay_respects_shared_owner_filters_and_readiness() -> Result<()>
{
    use river_pilot_harness::{
        compaction::ReasoningReplay, dialect::Dialect, item::ReasoningSource,
    };

    // Unready earlier fixed-list provider must not shadow ready later providers.
    let mut unready = Provider::new(
        "signed-out-fixed",
        Api::Responses,
        "http://127.0.0.1:9",
        Credential::Session("missing-account".into()),
    );
    unready.models.fixed = vec!["claude-sonnet-4-6".into(), "gemini-4-neon".into()];

    // Three providers sharing one listing URL with owner filters, matching the
    // shipped multi-API preset layout (Responses excludes anthropic/gemini;
    // Messages keeps anthropic; Interactions keeps gemini).
    let shared = ModelServer::serving(&[
        ("gpt-6-astra", "openai"),
        ("claude-sonnet-4-6", "anthropic"),
        ("gemini-4-neon", "gemini"),
    ])
    .await;

    let shared_models_url = format!("{}/models", shared.base_url);
    let shared_cred = Credential::Token("shared-key".into());

    let mut gateway_responses = shared.provider("gateway", Api::Responses);
    gateway_responses.credential = shared_cred.clone();
    gateway_responses.models.url = Some(shared_models_url.clone());
    gateway_responses.models.except_owned_by = vec!["anthropic".into(), "gemini".into()];
    gateway_responses.owner_dialects.insert(
        "anthropic".into(),
        Dialect {
            reasoning_text: true,
            ..Dialect::default()
        },
    );

    let mut gateway_messages = shared.provider("gateway-messages", Api::Messages);
    gateway_messages.credential = shared_cred.clone();
    gateway_messages.models.url = Some(shared_models_url.clone());
    gateway_messages.models.owned_by = vec!["anthropic".into()];

    let mut gateway_interactions = shared.provider("gateway-interactions", Api::Interactions);
    gateway_interactions.credential = shared_cred;
    gateway_interactions.models.url = Some(shared_models_url);
    gateway_interactions.models.owned_by = vec!["gemini".into()];

    let config = config_with(vec![
        unready,
        gateway_responses.clone(),
        gateway_messages.clone(),
        gateway_interactions.clone(),
    ]);
    let (_root, core) = core_with(config, None);
    let client = RoutedClient::new(core.clone());

    // Before the shared listing is cached, bare model IDs fall back to All.
    assert_eq!(
        client.reasoning_replay("claude-sonnet-4-6"),
        ReasoningReplay::All
    );
    assert_eq!(
        client.reasoning_replay("gemini-4-neon"),
        ReasoningReplay::All
    );

    // Populate the shared listing once (all three share the same listing key).
    core.state.catalog.models(&gateway_responses, false).await?;

    // Bare model IDs select the filtered provider's wire API BEFORE `cached` is set.
    assert_eq!(
        client.reasoning_replay("gpt-6-astra"),
        ReasoningReplay::Responses {
            source: ReasoningSource::scope("gateway"),
            reasoning_text: false,
        }
    );
    assert_eq!(
        client.reasoning_replay("claude-sonnet-4-6"),
        ReasoningReplay::Messages
    );
    assert_eq!(
        client.reasoning_replay("gemini-4-neon"),
        ReasoningReplay::Interactions
    );

    // Populate `cached` for each bare model ID and verify the cached client matches.
    for (model_id, expected) in [
        ("claude-sonnet-4-6", ReasoningReplay::Messages),
        ("gemini-4-neon", ReasoningReplay::Interactions),
    ] {
        let r = route(&core.state, model_id).await?;
        let _ = client.client_for(r, model_id)?;
        assert_eq!(client.reasoning_replay(model_id), expected);
    }

    // Explicit `gateway/claude-sonnet-4-6` is excluded by `gateway`'s `except_owned_by`,
    // so `resolved_owner` must report `Some(None)` rather than the filtered-out `"anthropic"` owner.
    assert_eq!(
        core.state
            .catalog
            .resolved_owner(&gateway_responses, "claude-sonnet-4-6"),
        Some(None)
    );
    assert_eq!(
        core.state
            .catalog
            .resolved_owner(&gateway_responses, "gpt-6-astra"),
        Some(Some("openai".to_owned()))
    );
    Ok(())
}

#[tokio::test]
async fn routed_client_reasoning_replay_invalidates_cached_policy_on_owner_or_source_change()
-> Result<()> {
    use river_pilot_harness::{
        compaction::ReasoningReplay, dialect::Dialect, item::ReasoningSource,
    };

    // Default dialect enables `reasoning_text` while `"acme"` owner dialect disables it,
    // both sharing the same `reasoning_scope`.
    let server = ModelServer::serving(&[("m1", "acme")]).await;
    let mut provider = server.provider("gw", Api::Chat);
    provider.dialect.reasoning_scope = "shared".into();
    provider.dialect.reasoning_text = true;
    provider.owner_dialects.insert(
        "acme".into(),
        Dialect {
            reasoning_scope: "shared".into(),
            reasoning_text: false,
            ..Dialect::default()
        },
    );
    provider.owner_dialects.insert(
        "beta".into(),
        Dialect {
            reasoning_scope: "shared".into(),
            reasoning_text: true,
            ..Dialect::default()
        },
    );

    let (_root, core) = core_with(config_with(vec![provider.clone()]), None);
    let client = RoutedClient::new(core.clone());

    // Populate listing and cached client under owner `"acme"` (`reasoning_text = false`).
    let initial_route = route(&core.state, "gw/m1").await?;
    assert_eq!(initial_route.owned_by.as_deref(), Some("acme"));
    let _ = client.client_for(initial_route, "gw/m1")?;
    assert_eq!(
        client.reasoning_replay("gw/m1"),
        ReasoningReplay::Chat {
            source: ReasoningSource::scope("shared"),
            reasoning_text: false,
            open_router_model: None,
        }
    );

    // 1. Refreshing the listing to a new owner (`"beta"`) invalidates the cached replay
    //    policy immediately before the next request runs.
    {
        let slot = core
            .state
            .catalog
            .slot(&provider)
            .expect("listing slot cached");
        *slot.cached.write() = Some(CachedModels {
            loaded: Instant::now(),
            models: vec![ModelEntry {
                id: "m1".into(),
                owned_by: Some("beta".into()),
                ..ModelEntry::default()
            }],
        });
    }
    assert_eq!(
        client.reasoning_replay("gw/m1"),
        ReasoningReplay::Chat {
            source: ReasoningSource::scope("shared"),
            reasoning_text: true,
            open_router_model: None,
        }
    );

    // Restore `"acme"` and re-cache `reasoning_text = false`, then switch the provider
    // from listing to `models.fixed`: `Catalog::route` now resolves `owned_by = None`
    // (default dialect, `reasoning_text = true`), so the cached `"acme"` policy must
    // invalidate immediately.
    {
        let slot = core
            .state
            .catalog
            .slot(&provider)
            .expect("listing slot cached");
        *slot.cached.write() = Some(CachedModels {
            loaded: Instant::now(),
            models: vec![ModelEntry {
                id: "m1".into(),
                owned_by: Some("acme".into()),
                ..ModelEntry::default()
            }],
        });
    }
    let acme_route = route(&core.state, "gw/m1").await?;
    let _ = client.client_for(acme_route, "gw/m1")?;
    assert_eq!(
        client.reasoning_replay("gw/m1"),
        ReasoningReplay::Chat {
            source: ReasoningSource::scope("shared"),
            reasoning_text: false,
            open_router_model: None,
        }
    );

    {
        let mut cfg = core.state.config.lock();
        let entry = cfg.providers.iter_mut().find(|p| p.id == "gw").unwrap();
        entry.models.url = None;
        entry.models.fixed = vec!["m1".into()];
    }
    assert_eq!(
        client.reasoning_replay("gw/m1"),
        ReasoningReplay::Chat {
            source: ReasoningSource::scope("shared"),
            reasoning_text: true,
            open_router_model: None,
        }
    );
    // Confirm actual routing agrees with the updated replay policy.
    let fixed_route = route(&core.state, "gw/m1").await?;
    assert_eq!(fixed_route.owned_by, None);
    assert!(fixed_route.dialect.reasoning_text);
    Ok(())
}

#[tokio::test]
async fn routed_client_reasoning_replay_drops_cached_policy_when_earlier_provider_recovers()
-> Result<()> {
    use river_pilot_harness::{compaction::ReasoningReplay, item::ReasoningSource};

    // Earlier listed provider starts unready (signed out); later fixed-list Chat
    // provider disables `reasoning_text` and gets cached for bare `"shared-model"`.
    let primary_server = ModelServer::serving(&[("shared-model", "acme")]).await;
    let mut primary = primary_server.provider("primary", Api::Chat);
    primary.credential = Credential::Session("primary-acct".into());
    primary.dialect.reasoning_text = true;

    let mut fallback = Provider::new(
        "fallback",
        Api::Chat,
        "http://127.0.0.1:9",
        Credential::None,
    );
    fallback.models.fixed = vec!["shared-model".into()];

    let (_root, core) = core_with(config_with(vec![primary.clone(), fallback]), None);
    let client = RoutedClient::new(core.clone());

    // While `primary` is signed out, bare `"shared-model"` routes to and caches `fallback`.
    let fallback_route = route(&core.state, "shared-model").await?;
    assert_eq!(fallback_route.provider.id, "fallback");
    let _ = client.client_for(fallback_route, "shared-model")?;
    assert_eq!(
        client.reasoning_replay("shared-model"),
        ReasoningReplay::Chat {
            source: ReasoningSource::scope("fallback"),
            reasoning_text: false,
            open_router_model: None,
        }
    );

    // `primary` recovers (becomes ready) before its listing is fetched: priority is
    // now uncertain, so `reasoning_replay` must not reuse `fallback`'s cached policy.
    {
        let mut cfg = core.state.config.lock();
        cfg.providers
            .iter_mut()
            .find(|p| p.id == "primary")
            .unwrap()
            .credential = Credential::None;
    }
    assert_eq!(
        client.reasoning_replay("shared-model"),
        ReasoningReplay::All
    );

    // Once `primary`'s listing is cached, bare `"shared-model"` resolves to `primary`.
    let refreshed_primary = core
        .state
        .config
        .lock()
        .providers
        .iter()
        .find(|p| p.id == "primary")
        .unwrap()
        .clone();
    core.state.catalog.models(&refreshed_primary, false).await?;
    assert_eq!(
        client.reasoning_replay("shared-model"),
        ReasoningReplay::Chat {
            source: ReasoningSource::scope("primary"),
            reasoning_text: true,
            open_router_model: None,
        }
    );
    Ok(())
}
