use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;

use super::*;

const PROJECT: &str = "0123456789abcdef0123456789abcdef";

/// A reporter whose requests land in `sent` and end as `outcome` says.
fn unanswered(data: &Path, outcome: Outcome) -> (Usage, Arc<Mutex<Vec<Value>>>, Arc<AtomicUsize>) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let calls = Arc::new(AtomicUsize::new(0));
    let (kept, counted) = (sent.clone(), calls.clone());
    let send: Poster = Arc::new(move |body| {
        counted.fetch_add(1, Ordering::SeqCst);
        kept.lock().push(body);
        Box::pin(async move { outcome })
    });
    (Usage::with(PROJECT, "1.2.3", data, send), sent, calls)
}

/// `unanswered` once it has followed the daemon's record, kept in `data`.
fn settled(data: &Path, outcome: Outcome) -> (Usage, Arc<Mutex<Vec<Value>>>, Arc<AtomicUsize>) {
    let made = unanswered(data, outcome);
    assert!(made.0.follow_reset(Some(data)));
    made
}

/// A reporter whose first-launch card was answered with usage analytics on.
fn reporter(data: &Path, outcome: Outcome) -> (Usage, Arc<Mutex<Vec<Value>>>, Arc<AtomicUsize>) {
    let made = settled(data, outcome);
    made.0.set(true, false).unwrap();
    made
}

fn inner(usage: &Usage) -> &Reporter {
    usage.0.as_deref().unwrap()
}

fn allowlist_file() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../src/usageAllowlist.json")
}

#[test]
fn a_test_run_never_reports() {
    let data = tempfile::tempdir().unwrap();
    let usage = Usage::open(data.path(), "1.2.3");
    usage.track(UsageEvent::AppOpened);
    assert_eq!(
        usage.state(),
        UsageState {
            available: false,
            on: false,
            asked: false
        }
    );
    assert!(!data.path().join("usage.json").exists());
}

#[tokio::test]
async fn events_go_to_mixpanel_under_a_random_install_with_nothing_of_the_users() {
    let data = tempfile::tempdir().unwrap();
    let (usage, sent, _) = reporter(data.path(), Outcome::Accepted);
    usage.track(UsageEvent::AppOpened);
    usage.track(WindowEvent::ViewOpened(View::Settings(
        SettingsView::Privacy,
    )));
    usage.track(UsageEvent::MessageSent {
        attachments: 2,
        delivery: Delivery::Steer,
    });
    usage.track(UsageEvent::ApprovalAnswered { allow: false });
    assert_eq!(inner(&usage).flush().await, Next::Idle);

    let sent = sent.lock();
    let batch = sent[0].as_array().unwrap();
    let names: Vec<&str> = batch
        .iter()
        .map(|event| event["event"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "app_opened",
            "view_opened",
            "message_sent",
            "approval_answered"
        ]
    );
    let install = inner(&usage).state.lock().saved.install.clone().unwrap();
    assert!(uuid::Uuid::parse_str(&install).is_ok());
    for event in batch {
        let properties = event["properties"].as_object().unwrap();
        assert_eq!(properties["token"], PROJECT);
        assert_eq!(properties["distinct_id"], format!("$device:{install}"));
        assert!(properties["$insert_id"].is_string());
        assert!(properties["time"].is_i64());
    }
    assert_eq!(batch[1]["properties"]["pane"], "settings");
    assert_eq!(batch[1]["properties"]["view"], "privacy");
    assert_eq!(batch[2]["properties"]["attachments"], 2);
    assert_eq!(batch[2]["properties"]["delivery"], "steer");
    assert_eq!(batch[3]["properties"]["allow"], false);
    // Every property is one the allowlist names or one of the app's own.
    let own = [
        "token",
        "distinct_id",
        "$device_id",
        "$insert_id",
        "time",
        "$os",
        "$app_version_string",
    ];
    let allowed = allowlist();
    for event in batch {
        let shapes = allowed[event["event"].as_str().unwrap()]
            .as_array()
            .unwrap();
        for name in event["properties"].as_object().unwrap().keys() {
            assert!(
                own.contains(&name.as_str())
                    || shapes.iter().any(|shape| shape.get(name).is_some()),
                "{name} is not in the allowlist"
            );
        }
    }
}

#[tokio::test]
async fn a_batch_that_does_not_get_through_is_kept_and_a_refused_one_is_dropped() {
    let data = tempfile::tempdir().unwrap();
    let (usage, sent, _) = reporter(data.path(), Outcome::Unreachable);
    usage.track(UsageEvent::ThreadStarted);
    assert_eq!(inner(&usage).flush().await, Next::Later);
    assert_eq!(inner(&usage).flush().await, Next::Later);
    // The same event under the same id, so Mixpanel counts it once.
    {
        let sent = sent.lock();
        assert_eq!(
            sent[0][0]["properties"]["$insert_id"],
            sent[1][0]["properties"]["$insert_id"]
        );
    }
    assert_eq!(inner(&usage).state.lock().queue.len(), 1);

    let data = tempfile::tempdir().unwrap();
    let (usage, _, calls) = reporter(data.path(), Outcome::Refused);
    usage.track(UsageEvent::QuestionAnswered);
    assert_eq!(inner(&usage).flush().await, Next::Idle);
    assert_eq!(inner(&usage).flush().await, Next::Idle);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_long_wait_goes_out_in_batches_and_keeps_only_the_newest() {
    let data = tempfile::tempdir().unwrap();
    let (usage, sent, _) = reporter(data.path(), Outcome::Accepted);
    for _ in 0..QUEUE_LIMIT + 10 {
        usage.track(UsageEvent::AppForegrounded);
    }
    assert_eq!(inner(&usage).state.lock().queue.len(), QUEUE_LIMIT);
    assert_eq!(inner(&usage).flush().await, Next::More);
    assert_eq!(sent.lock()[0].as_array().unwrap().len(), BATCH);
}

#[tokio::test]
async fn nothing_is_sent_until_the_first_launch_card_is_answered() {
    let data = tempfile::tempdir().unwrap();
    let (usage, sent, calls) = settled(data.path(), Outcome::Accepted);
    assert_eq!(
        usage.state(),
        UsageState {
            available: true,
            on: true,
            asked: false
        }
    );
    usage.track(UsageEvent::AppOpened);
    assert_eq!(inner(&usage).flush().await, Next::Idle);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Answered with the box left checked: what waited goes, and the answer
    // is kept for the next launch.
    assert!(usage.set(true, false).unwrap().asked);
    inner(&usage).flush().await;
    assert_eq!(sent.lock()[0][0]["event"], json!("app_opened"));
    let (again, _, _) = settled(data.path(), Outcome::Accepted);
    assert!(again.state().asked);

    // Answered with the box cleared: nothing that waited is ever sent.
    let other = tempfile::tempdir().unwrap();
    let (declined, _, calls) = settled(other.path(), Outcome::Accepted);
    declined.track(UsageEvent::AppOpened);
    assert_eq!(
        declined.set(false, false).unwrap(),
        UsageState {
            available: true,
            on: false,
            asked: true
        }
    );
    assert_eq!(inner(&declined).flush().await, Next::Idle);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(inner(&declined).state.lock().saved.install, None);
}

#[tokio::test]
async fn off_drops_what_waits_and_the_install_id_and_on_starts_a_new_one() {
    let data = tempfile::tempdir().unwrap();
    let (usage, sent, calls) = reporter(data.path(), Outcome::Accepted);
    let first = inner(&usage).state.lock().saved.install.clone().unwrap();
    // The id is kept across launches while on.
    let (again, _, _) = reporter(data.path(), Outcome::Accepted);
    assert_eq!(
        inner(&again).state.lock().saved.install,
        Some(first.clone())
    );

    usage.track(UsageEvent::ThreadStarted);
    assert!(!usage.set(false, false).unwrap().on);
    usage.track(UsageEvent::ThreadStarted);
    assert_eq!(inner(&usage).flush().await, Next::Idle);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let file = fs_err::read_to_string(data.path().join("usage.json")).unwrap();
    assert_eq!(file, r#"{"off":true,"asked":true}"#);
    // Off stays off at the next launch, with no id made.
    let (later, _, _) = unanswered(data.path(), Outcome::Accepted);
    assert!(!later.state().on);
    assert_eq!(inner(&later).state.lock().saved.install, None);

    assert!(usage.set(true, false).unwrap().on);
    let second = inner(&usage).state.lock().saved.install.clone().unwrap();
    assert_ne!(second, first);
    usage.track(UsageEvent::ThreadStarted);
    inner(&usage).flush().await;
    assert_eq!(sent.lock()[0][0]["properties"]["$device_id"], json!(second));
}

#[test]
fn the_window_reports_only_values_the_allowlist_names() {
    let read = |text: &str| serde_json::from_str::<WindowEvent>(text);
    assert_eq!(
        read(r#"{"event":"view_opened","pane":"main","view":"inbox"}"#).unwrap(),
        WindowEvent::ViewOpened(View::Main(MainView::Inbox))
    );
    assert!(read(r#"{"event":"command_run","command":"new_thread","via":"key"}"#).is_ok());
    // A page of another pane, a made-up command, and an event only the host reports.
    assert!(read(r#"{"event":"view_opened","pane":"main","view":"privacy"}"#).is_err());
    assert!(read(r#"{"event":"command_run","command":"/Users/me/secret","via":"key"}"#).is_err());
    assert!(read(r#"{"event":"command_run","command":"send","via":"key"}"#).is_err());
    assert!(read(r#"{"event":"message_sent","attachments":1,"delivery":"now"}"#).is_err());
    assert!(read(r#"{"event":"setup_step_shown","step":"connect"}"#).is_ok());
    assert!(read(r#"{"event":"setup_step_shown","step":"My project"}"#).is_err());
    assert!(read(r#"{"event":"sign_in","step":"started"}"#).is_err());
    assert!(read(r#"{"event":"sessions_imported","imported":2,"failed":"x"}"#).is_err());
    // Anything else the window adds is not carried.
    let event =
        read(r#"{"event":"palette_picked","kind":"thread","title":"Fix the bug"}"#).unwrap();
    assert_eq!(
        serde_json::to_value(UsageEvent::from(event)).unwrap(),
        json!({ "event": "palette_picked", "kind": "thread" })
    );
}

/// A provider and model are named only where both are public names.
#[test]
fn a_model_is_named_only_for_a_hosted_preset_at_its_own_address_and_a_catalog_name() {
    use river_pilot_core::provider::preset;
    let home = |id: &str| preset(id).unwrap().providers[0].base_url.clone();
    // At the address the preset itself gives, the model the preset recommends.
    let of = |reference: &str| {
        let provider = reference.split('/').next().unwrap();
        let used = ModelUsed::of(reference, &home(provider));
        (used.provider, used.model)
    };
    let named = |provider: &str, model: &str| (provider.to_owned(), model.to_owned());
    let listed = preset("openai").unwrap().recommended_model.clone();
    assert!(!listed.is_empty());
    let reference = format!("openai/{listed}");
    assert_eq!(of(&reference), named("openai", &listed));
    // A trailing slash or another case is the same address.
    let slashed = format!("{}/", home("openai").to_uppercase());
    assert_eq!(ModelUsed::of(&reference, &slashed).model, listed);
    // Every name on the list was written into this build: none is a pattern.
    assert!(listed_models().iter().all(|name| !name.contains('*')));
    // A name this build does not list is not sent, whatever its shape: the
    // user's own model at a hosted provider, a tuned one, a fine-tune (which
    // carries its organization), an account's own, and one made to look listed.
    for reference in [
        "openai/payroll-lora",
        "openai/gpt-5-acme-internal",
        "openai/ft:gpt-5:acme:secret:1",
        "openai/a model with spaces",
        "google/tunedModels/my-private-tune",
        "fireworks/accounts/acme/models/secret",
        "fireworks/accounts/fireworks/models/unlisted",
    ] {
        let provider = reference.split('/').next().unwrap();
        assert_eq!(of(reference), named(provider, "other"), "{reference}");
    }
    assert_eq!(
        of(&format!("openai/{}", "a".repeat(81))),
        named("openai", "other")
    );
    // A built-in provider pointed at a gateway of the user's own serves the
    // user's names, as does one whose address is not known.
    let other = named("other", "other");
    for base_url in ["https://llm.acme.example/v1", "", "  "] {
        let used = ModelUsed::of("openai/payroll-lora", base_url);
        assert_eq!((used.provider, used.model), other, "{base_url:?}");
    }
    // Another built-in provider's address is not this one's.
    let used = ModelUsed::of(&reference, &home("deepseek"));
    assert_eq!((used.provider, used.model), other);
    // A server of the user's own, a local one, an unknown provider, and no provider at all.
    for reference in [
        "custom/internal",
        "ollama/llama",
        &format!("acme-gateway/{listed}"),
        "default",
        "",
    ] {
        let used = ModelUsed::of(reference, &home("openai"));
        assert_eq!((used.provider, used.model), other, "{reference}");
    }
    // The window hands over the reference and the address; only what is kept goes on.
    let read = |sent: Value| {
        let event: WindowEvent =
            serde_json::from_value(json!({ "event": "model_used", "model": sent })).unwrap();
        serde_json::to_value(UsageEvent::from(event)).unwrap()
    };
    assert_eq!(
        read(json!({ "reference": reference, "baseUrl": home("openai") })),
        json!({ "event": "model_used", "provider": "openai", "model": listed })
    );
    for sent in [
        json!({ "reference": "openai/payroll-lora", "baseUrl": "https://llm.acme.example/v1" }),
        json!({ "reference": reference }),
        json!({ "reference": "acme-gateway/secret", "baseUrl": home("openai") }),
    ] {
        assert_eq!(
            read(sent),
            json!({ "event": "model_used", "provider": "other", "model": "other" })
        );
    }
}

/// What the host does is reported by its kind, and what the window does by
/// itself is not.
#[test]
fn an_action_is_reported_by_its_kind_and_automatic_ones_are_not() {
    let event = |name: &str| serde_json::to_value(UsageEvent::of_workflow(name)).unwrap();
    assert_eq!(event("create"), json!({ "event": "thread_started" }));
    assert_eq!(
        event("build_plan"),
        json!({ "event": "plan_action", "action": "build" })
    );
    assert_eq!(event("refresh_prs"), Value::Null);
    assert_eq!(event("update_plan"), Value::Null);
    let event = |name: &str| serde_json::to_value(UsageEvent::of_backend(name)).unwrap();
    assert_eq!(
        event("phone_allow"),
        json!({ "event": "phone_action", "action": "allow" })
    );
    assert_eq!(event("thread_host"), Value::Null);
    let action = |value: Value| {
        UsageEvent::of_action(&serde_json::from_value(value).unwrap())
            .map(|event| serde_json::to_value(event).unwrap())
    };
    assert_eq!(
        action(json!({ "action": "stop", "id": "t" })),
        Some(json!({ "event": "thread_action", "action": "stop" }))
    );
    assert_eq!(
        action(json!({ "action": "select_thread", "id": "t" })),
        None
    );
}

/// `usageAllowlist.json` is the allowlist as the code has it: a new event or
/// value changes the file in the same commit
/// (`UPDATE_USAGE_ALLOWLIST=1 cargo test -p river-pilot --lib usage`).
#[test]
fn the_allowlist_file_matches_the_code() {
    let text = format!("{}\n", serde_json::to_string_pretty(&allowlist()).unwrap());
    if std::env::var_os("UPDATE_USAGE_ALLOWLIST").is_some() {
        fs_err::write(allowlist_file(), &text).unwrap();
    }
    assert_eq!(
        // A Windows checkout may hold the file with its own line endings.
        fs_err::read_to_string(allowlist_file())
            .unwrap()
            .replace("\r\n", "\n"),
        text,
        "usageAllowlist.json is out of date: run with UPDATE_USAGE_ALLOWLIST=1"
    );
}

/// The privacy page lists every event and every property by name.
#[test]
fn the_privacy_page_lists_every_event() {
    let page = fs_err::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../docs/privacy.md"),
    )
    .unwrap();
    let section = page
        .split("## Usage analytics in the desktop app")
        .nth(1)
        .expect("docs/privacy.md has the desktop section");
    let section = section.split("\n## ").next().unwrap();
    for (event, shapes) in allowlist().as_object().unwrap() {
        assert!(
            section.contains(&format!("`{event}`")),
            "{event} is not listed"
        );
        for shape in shapes.as_array().unwrap() {
            for property in shape.as_object().unwrap().keys() {
                assert!(
                    section.contains(&format!("`{property}`")),
                    "{event}'s {property} is not listed"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_full_reset_drops_what_waits_and_starts_a_new_install() {
    let data = tempfile::tempdir().unwrap();
    let (usage, sent, _) = reporter(data.path(), Outcome::Accepted);
    let before = inner(&usage).state.lock().saved.install.clone().unwrap();
    usage.track(UsageEvent::ThreadStarted);
    usage.reset(Some(data.path()));
    assert_eq!(inner(&usage).flush().await, Next::Idle);
    assert!(sent.lock().is_empty());

    let after = inner(&usage).state.lock().saved.install.clone().unwrap();
    assert_ne!(after, before);
    // A first launch again: the card is answered before anything goes.
    assert!(!usage.state().asked);
    usage.set(true, false).unwrap();
    usage.track(UsageEvent::ThreadStarted);
    inner(&usage).flush().await;
    let properties = sent.lock()[0][0]["properties"].clone();
    assert_eq!(properties["$device_id"], json!(after));
    assert_eq!(properties["$app_version_string"], json!("1.2.3"));
    // The next launch keeps the new one.
    let (again, _, _) = reporter(data.path(), Outcome::Accepted);
    assert_eq!(inner(&again).state.lock().saved.install, Some(after));

    // A reset turned off comes back on, with the card to answer again.
    usage.set(false, false).unwrap();
    usage.reset(Some(data.path()));
    assert_eq!(
        usage.state(),
        UsageState {
            available: true,
            on: true,
            asked: false
        }
    );
}

/// The daemon's record of a full reset asked for and not yet done, and its
/// receipt once it is, as `local_history` writes them.
fn record_reset(data: &Path, id: &str, done: bool) {
    let _ = std::fs::remove_file(data.join("full-reset.json"));
    if done {
        let receipt =
            json!({ "id": id, "deletedAt": "2026-01-01T00:00:00Z", "scope": "everything" });
        std::fs::write(data.join("local-history-deleted.json"), receipt.to_string()).unwrap();
    } else {
        let marker = json!({ "id": id, "requestedAt": "2026-01-01T00:00:00Z" });
        std::fs::write(data.join("full-reset.json"), marker.to_string()).unwrap();
    }
}

/// A full reset starts usage analytics over once, whoever notices it first:
/// the host when the daemon takes it, the window's word, or the next launch
/// when neither got to keep the new record.
#[tokio::test]
async fn a_full_reset_the_daemon_records_is_followed_once_and_at_the_next_launch() {
    let data = tempfile::tempdir().unwrap();
    let install = |usage: &Usage| inner(usage).state.lock().saved.install.clone();
    let (usage, sent, _) = reporter(data.path(), Outcome::Accepted);
    let first = install(&usage).unwrap();
    // No reset recorded: nothing to follow.
    usage.follow_reset(Some(data.path()));
    assert_eq!(install(&usage), Some(first.clone()));

    // The daemon took one: what waits is dropped and the card asks again.
    let id = uuid::Uuid::new_v4().to_string();
    record_reset(data.path(), &id, false);
    usage.track(UsageEvent::ThreadStarted);
    usage.follow_reset(Some(data.path()));
    let second = install(&usage).unwrap();
    assert_ne!(second, first);
    assert!(!usage.state().asked);
    assert_eq!(inner(&usage).flush().await, Next::Idle);
    assert!(sent.lock().is_empty());
    // The same reset is followed once: again here, on the window's word,
    // once it is done, and at the next launch.
    usage.follow_reset(Some(data.path()));
    record_reset(data.path(), &id, true);
    usage.follow_reset(Some(data.path()));
    assert_eq!(install(&usage), Some(second.clone()));
    let (again, _, _) = settled(data.path(), Outcome::Accepted);
    assert_eq!(install(&again), Some(second.clone()));

    // A reset nothing here heard of, the window closed before it could say
    // so: the next launch starts over, and an opt-out does not outlive it.
    again.set(false, false).unwrap();
    let later = uuid::Uuid::new_v4().to_string();
    record_reset(data.path(), &later, true);
    let (launched, _, _) = settled(data.path(), Outcome::Accepted);
    let third = install(&launched).unwrap();
    assert_ne!(third, second);
    assert_eq!(
        launched.state(),
        UsageState {
            available: true,
            on: true,
            asked: false
        }
    );
    // A deletion of history alone is no reset.
    let history = json!({ "id": uuid::Uuid::new_v4().to_string(), "deletedAt": "2026-01-01T00:00:00Z", "scope": "history" });
    std::fs::write(
        data.path().join("local-history-deleted.json"),
        history.to_string(),
    )
    .unwrap();
    let (kept, _, _) = settled(data.path(), Outcome::Accepted);
    assert_eq!(install(&kept), Some(third));
}

/// A reset whose new record could not be kept reports nothing, and the next
/// launch starts over again rather than going on under the old id.
#[cfg(unix)]
#[tokio::test]
async fn a_full_reset_that_cannot_be_saved_reports_nothing_and_is_tried_again() {
    use std::os::unix::fs::PermissionsExt;
    let data = tempfile::tempdir().unwrap();
    let (usage, sent, _) = reporter(data.path(), Outcome::Accepted);
    let old = inner(&usage).state.lock().saved.install.clone().unwrap();
    record_reset(data.path(), &uuid::Uuid::new_v4().to_string(), false);
    let writable = std::fs::metadata(data.path()).unwrap().permissions();
    std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
    usage.follow_reset(Some(data.path()));
    std::fs::set_permissions(data.path(), writable).unwrap();
    assert_eq!(inner(&usage).state.lock().saved.install, None);
    assert!(!usage.state().on);
    usage.track(UsageEvent::ThreadStarted);
    assert_eq!(inner(&usage).flush().await, Next::Idle);
    assert!(sent.lock().is_empty());
    // The old record is still on disk; the next launch does not go on with it.
    let (launched, _, _) = settled(data.path(), Outcome::Accepted);
    let new = inner(&launched).state.lock().saved.install.clone().unwrap();
    assert_ne!(new, old);
    assert!(!launched.state().asked);

    // A reset record that cannot be understood: whether one is owed is not
    // known, so nothing is sent until it is, and the choice stands.
    launched.set(true, false).unwrap();
    std::fs::write(data.path().join("full-reset.json"), "{").unwrap();
    let (unknown, sent, _) = unanswered(data.path(), Outcome::Accepted);
    assert!(!unknown.follow_reset(Some(data.path())));
    unknown.track(UsageEvent::ThreadStarted);
    assert_eq!(inner(&unknown).flush().await, Next::Idle);
    assert!(sent.lock().is_empty());
    std::fs::remove_file(data.path().join("full-reset.json")).unwrap();
    assert!(unknown.follow_reset(Some(data.path())));
    assert_eq!(inner(&unknown).flush().await, Next::Idle);
    assert_eq!(sent.lock().len(), 1);
}

/// The window's daemon may keep its data apart from the app's own: its
/// record is the one followed, before anything is sent, and one lying in the
/// app's directory is another daemon's.
#[tokio::test]
async fn a_full_reset_is_read_from_the_daemon_s_directory_before_anything_is_sent() {
    let (app, daemon) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (before, _, _) = reporter(app.path(), Outcome::Accepted);
    let old = inner(&before).state.lock().saved.install.clone();
    record_reset(app.path(), &uuid::Uuid::new_v4().to_string(), true);
    let (usage, sent, _) = unanswered(app.path(), Outcome::Accepted);
    usage.track(UsageEvent::AppOpened);
    assert_eq!(inner(&usage).flush().await, Next::Idle);
    assert!(sent.lock().is_empty());
    usage.follow_reset(Some(daemon.path()));
    assert_eq!(inner(&usage).state.lock().saved.install, old);

    record_reset(daemon.path(), &uuid::Uuid::new_v4().to_string(), true);
    let (usage, sent, _) = unanswered(app.path(), Outcome::Accepted);
    usage.track(UsageEvent::AppOpened);
    usage.follow_reset(Some(daemon.path()));
    let new = inner(&usage).state.lock().saved.install.clone();
    assert!(new.is_some() && new != old);
    assert!(
        !usage
            .settled_state(async { Ok(Some(daemon.path().to_owned())) })
            .await
            .asked
    );
    // The window's word on the same reset does not start over again.
    usage.reset(Some(daemon.path()));
    assert_eq!(inner(&usage).state.lock().saved.install, new);
    assert_eq!(inner(&usage).flush().await, Next::Idle);
    assert!(sent.lock().is_empty());
}

/// A reset another window of the same daemon asked for, while this app runs
/// and reports: nothing more goes out under the old id or the old answer.
#[tokio::test]
async fn a_full_reset_another_window_asks_for_is_followed_while_reporting() {
    let data = tempfile::tempdir().unwrap();
    let root = || async { Ok(Some(data.path().to_owned())) };
    let install = |usage: &Usage| inner(usage).state.lock().saved.install.clone();
    let (usage, sent, _) = reporter(data.path(), Outcome::Accepted);
    usage.track(UsageEvent::AppOpened);
    assert_eq!(usage.send_next(root()).await, Next::Idle);
    assert_eq!(sent.lock().len(), 1);
    let old = install(&usage).unwrap();

    // Found before the next batch: what waits is dropped, unsent.
    record_reset(data.path(), &uuid::Uuid::new_v4().to_string(), true);
    usage.track(UsageEvent::ThreadStarted);
    assert_eq!(usage.send_next(root()).await, Next::Idle);
    assert_eq!(sent.lock().len(), 1);
    let new = install(&usage).unwrap();
    assert_ne!(new, old);
    // This window, reloaded, shows the card again, and its answer stands.
    assert!(!usage.settled_state(root()).await.asked);
    usage.set(true, false).unwrap();
    assert!(usage.settled_state(root()).await.asked);
    usage.track(UsageEvent::ThreadStarted);
    assert_eq!(usage.send_next(root()).await, Next::Idle);
    assert_eq!(
        sent.lock()[1][0]["properties"]["$device_id"],
        json!(new.clone())
    );

    // Found by the reloaded window first, with nothing waiting to be sent.
    record_reset(data.path(), &uuid::Uuid::new_v4().to_string(), true);
    assert!(!usage.settled_state(root()).await.asked);
    assert_ne!(install(&usage), Some(new));

    // A record that can no longer be read holds the batch until it can.
    usage.set(true, false).unwrap();
    usage.track(UsageEvent::ThreadStarted);
    let lost = async { Err(anyhow::anyhow!("no daemon")) };
    assert_eq!(usage.send_next(lost).await, Next::Later);
    assert_eq!(sent.lock().len(), 2);
    assert_eq!(usage.send_next(root()).await, Next::Idle);
    assert_eq!(sent.lock().len(), 3);
}

/// Two running apps that share a data directory: a choice made in one is the
/// other's before its next batch, and the first-launch card left open in one
/// never undoes a choice made in the other.
#[tokio::test]
async fn a_choice_reaches_every_running_app_that_shares_the_file() {
    let data = tempfile::tempdir().unwrap();
    let root = || async { Ok(Some(data.path().to_owned())) };
    let install = |usage: &Usage| inner(usage).state.lock().saved.install.clone();
    let (one, _, _) = settled(data.path(), Outcome::Accepted);
    let (two, sent, _) = settled(data.path(), Outcome::Accepted);
    // One install, whichever app made its id.
    assert_eq!(install(&one), install(&two));
    one.set(true, true).unwrap();
    two.track(UsageEvent::AppOpened);
    assert_eq!(two.send_next(root()).await, Next::Idle);
    assert_eq!(sent.lock().len(), 1);

    // Off in one: the other drops what waits, unsent, and says so.
    two.track(UsageEvent::ThreadStarted);
    one.set(false, false).unwrap();
    assert_eq!(two.send_next(root()).await, Next::Idle);
    assert_eq!(sent.lock().len(), 1);
    assert_eq!(install(&two), None);
    assert!(!two.settled_state(root()).await.on);
    two.track(UsageEvent::ThreadStarted);
    assert!(inner(&two).state.lock().queue.is_empty());

    // On again in one: the other goes on under the same new id.
    one.set(true, false).unwrap();
    two.track(UsageEvent::ThreadStarted);
    assert_eq!(two.send_next(root()).await, Next::Idle);
    assert_eq!(install(&two), install(&one));

    // The daemon's reset is started over for once between them, and the
    // answer one gives next is not asked for again by the other.
    record_reset(data.path(), &uuid::Uuid::new_v4().to_string(), true);
    assert!(one.follow_reset(Some(data.path())));
    // The card shows in both; it is answered with no in one, then with yes
    // in the other, which has not heard.
    assert!(!two.settled_state(root()).await.asked);
    assert!(!one.set(false, true).unwrap().on);
    let stands = two.set(true, true).unwrap();
    assert!(!stands.on && stands.asked);
    assert!(two.follow_reset(Some(data.path())));
    assert!(!two.state().on && two.state().asked);
    // The switch in Settings is the user's later word.
    assert!(two.set(true, false).unwrap().on);
    assert!(one.settled_state(root()).await.on);

    // An opt-out that could not be kept is not undone by the file, which
    // still says on.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let writable = std::fs::metadata(data.path()).unwrap().permissions();
        std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        assert!(two.set(false, false).is_err());
        std::fs::set_permissions(data.path(), writable).unwrap();
        assert!(!two.settled_state(root()).await.on);
        two.track(UsageEvent::ThreadStarted);
        let before = sent.lock().len();
        assert_eq!(two.send_next(root()).await, Next::Idle);
        assert_eq!(sent.lock().len(), before);
    }
}

#[test]
fn mixpanel_s_answer_decides_what_became_of_a_batch() {
    assert_eq!(answered(br#"{"status":1}"#), Outcome::Accepted);
    assert_eq!(answered(br#"{"status":0,"error":"no"}"#), Outcome::Refused);
    assert_eq!(answered(b"<html>"), Outcome::Unreachable);
}

#[tokio::test]
async fn a_choice_that_cannot_be_saved_fails_and_nothing_is_reported() {
    // The data directory is gone, so `usage.json` cannot be written.
    let data = tempfile::tempdir().unwrap();
    let (usage, _, calls) = reporter(data.path(), Outcome::Accepted);
    let file = data.path().join("usage.json");
    let kept = fs_err::read_to_string(&file).unwrap();
    fs_err::remove_file(&file).unwrap();
    fs_err::create_dir(&file).unwrap();

    usage.track(UsageEvent::ThreadStarted);
    assert!(usage.set(false, false).is_err());
    // Off for this run, with what waited dropped and no id held.
    assert!(!usage.state().on);
    usage.track(UsageEvent::ThreadStarted);
    assert_eq!(inner(&usage).flush().await, Next::Idle);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(inner(&usage).state.lock().saved.install, None);
    // Turning it on cannot be kept either, and does not start reporting.
    assert!(usage.set(true, false).is_err());
    assert!(!usage.state().on);
    // No half-written file is left beside it.
    let beside: Vec<_> = fs_err::read_dir(data.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(
        beside
            .iter()
            .all(|name| name == "usage.json" || name == "usage.lock"),
        "{beside:?}"
    );

    // Once it can be written, the choice is kept whole.
    fs_err::remove_dir(&file).unwrap();
    fs_err::write(&file, kept).unwrap();
    assert!(!usage.set(false, false).unwrap().on);
    assert_eq!(
        fs_err::read_to_string(&file).unwrap(),
        r#"{"off":true,"asked":true}"#
    );
}

#[test]
fn a_record_that_cannot_be_understood_reports_nothing_and_asks_again() {
    let data = tempfile::tempdir().unwrap();
    fs_err::write(data.path().join("usage.json"), b"{\"off\":tr").unwrap();
    let (usage, _, _) = unanswered(data.path(), Outcome::Accepted);
    assert_eq!(
        usage.state(),
        UsageState {
            available: true,
            on: false,
            asked: false
        }
    );
    assert_eq!(inner(&usage).state.lock().saved.install, None);
    // None at all is a first launch: on, with the card to answer.
    let fresh = tempfile::tempdir().unwrap();
    let (first, _, _) = unanswered(fresh.path(), Outcome::Accepted);
    assert!(first.state().on);
    assert!(!first.state().asked);
}
