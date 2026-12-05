use std::sync::Arc;

use anyhow::Result;
use parking_lot::Mutex;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::{Action, Actor, dispatch},
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    delegation::PeerKind,
    model::Workspace,
    store::Store,
};

fn workspace() -> Workspace {
    Workspace {
        cwd: "/tmp".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

#[tokio::test]
async fn a_window_error_on_a_thread_goes_to_its_agent_once() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(&id, "Worker", workspace())?;
    let report = |error: &str| Action::ReportError {
        id: id.clone(),
        error: error.into(),
    };
    let first = dispatch(
        &core,
        Actor::User,
        report("opening document a.md: no such file"),
    )
    .await?;
    assert_eq!(first, json!({"sent": true}));
    let again = dispatch(
        &core,
        Actor::User,
        report("opening document a.md: no such file"),
    )
    .await?;
    assert_eq!(again, json!({"sent": false}), "a repeat is dropped");
    let inbox = core.state.store.lock().take_peers(&id, None)?.0;
    assert_eq!(inbox.len(), 1, "{inbox:?}");
    assert_eq!(inbox[0].from, crate::errors::SENDER);
    assert_eq!(inbox[0].kind, PeerKind::Failure);
    assert!(
        inbox[0]
            .text
            .contains("opening document a.md: no such file")
    );
    Ok(())
}

#[tokio::test]
async fn an_agent_may_not_report_errors_to_another_thread() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(&id, "Worker", workspace())?;
    let error = dispatch(
        &core,
        Actor::Agent(id.clone()),
        Action::ReportError {
            id: id.clone(),
            error: "boom".into(),
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("Agents may only"),
        "{error:#}"
    );
    Ok(())
}

#[tokio::test]
async fn a_needs_you_notice_is_shown_once_until_dismissed() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    crate::errors::needs_you(&core, "Sign in", "Run `river-pilot login`.");
    crate::errors::needs_you(&core, "Sign in", "Run `river-pilot login`.");
    let notices = core.state.notices.lock().clone();
    assert_eq!(notices.len(), 1);
    let left = dispatch(
        &core,
        Actor::User,
        Action::DismissNotice {
            notice: notices[0].id.clone(),
        },
    )
    .await?;
    assert_eq!(left, json!([]));
    assert!(core.state.notices.lock().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_card_that_offers_a_fix_is_one_per_account_and_links_the_latest_page() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let card = |account: &str, url: &str| crate::errors::Notice {
        url: Some(url.to_owned()),
        url_label: Some("Read the terms".to_owned()),
        sign_in: Some(account.to_owned()),
        ..crate::errors::Notice::new("Hosted terms to accept", "Accept them.")
    };
    crate::errors::show(&core, card("first", "https://terms.example/1"));
    crate::errors::show(&core, card("first", "https://terms.example/2"));
    // Another account of the same name gets a card of its own.
    crate::errors::show(&core, card("second", "https://terms.example/2"));
    let notices = core.state.notices.lock().clone();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert_eq!(notices[0].sign_in.as_deref(), Some("first"));
    assert_eq!(notices[0].url.as_deref(), Some("https://terms.example/2"));
    assert_eq!(notices[1].sign_in.as_deref(), Some("second"));
    assert_ne!(notices[0].id, notices[1].id);
    // Repeated open_providers cards deduplicate, while open_providers false vs true stay distinct.
    let limit = crate::errors::Notice {
        open_providers: true,
        ..crate::errors::Notice::new("Hosted limit reached", "Allowance spent.")
    };
    crate::errors::show(&core, limit.clone());
    crate::errors::show(&core, limit);
    crate::errors::show(
        &core,
        crate::errors::Notice::new("Hosted limit reached", "Allowance spent."),
    );
    let notices = core.state.notices.lock().clone();
    assert_eq!(notices.len(), 4, "{notices:?}");
    assert!(notices[2].open_providers);
    assert!(!notices[3].open_providers);
    Ok(())
}

#[test]
fn a_store_failure_reaches_the_window_as_one_sentence_and_a_refusal_as_itself() {
    let conn = rusqlite::Connection::open_in_memory().expect("memory database");
    conn.execute_batch(
        "PRAGMA foreign_keys=ON; CREATE TABLE threads(id TEXT PRIMARY KEY); CREATE TABLE journal(thread_id TEXT REFERENCES threads(id));",
    )
    .expect("schema");
    let failed = conn
        .execute("INSERT INTO journal(thread_id) VALUES('gone')", [])
        .map_err(anyhow::Error::from)
        .and_then(|_| anyhow::Ok(()))
        .map_err(|error| error.context("Recording the close"))
        .expect_err("the insert names a missing thread");
    assert!(format!("{failed:#}").contains("FOREIGN KEY"), "{failed:#}");
    assert_eq!(
        crate::errors::refusal(&failed),
        crate::errors::INTERNAL_FAILURE
    );

    let refused = anyhow::anyhow!("Thread t1 no longer exists");
    assert_eq!(
        crate::errors::refusal(&refused),
        "Thread t1 no longer exists"
    );
    let unsaved = anyhow::anyhow!("This thread has unsaved work").context("Closing t1");
    assert_eq!(
        crate::errors::refusal(&unsaved),
        "Closing t1: This thread has unsaved work"
    );
    let unreadable =
        anyhow::Error::from(serde_json::from_str::<serde_json::Value>("{").unwrap_err());
    assert_eq!(
        crate::errors::refusal(&unreadable),
        crate::errors::INTERNAL_FAILURE
    );
}

#[test]
fn a_folder_on_the_way_that_is_a_file_is_what_to_fix() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("config");
    fs_err::write(&folder, "preserve config data").unwrap();
    assert_eq!(
        crate::errors::diagnose(&folder.join("config.toml")),
        (folder, "is a file, expected a folder")
    );
}

#[test]
fn a_file_that_is_a_folder_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("worktree-broken.json");
    fs_err::create_dir(&record).unwrap();
    assert_eq!(
        crate::errors::diagnose(&record),
        (record, "is a folder, expected a file")
    );
}

#[test]
fn a_file_river_pilot_may_not_read_is_named() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("hosts.toml");
    fs_err::write(&file, "x").unwrap();
    fs_err::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads anything: there the file is only damaged.
    if std::fs::File::open(&file).is_ok() {
        return;
    }
    assert_eq!(
        crate::errors::diagnose(&file),
        (file, "River Pilot may not read it")
    );
}

#[test]
fn any_other_file_river_pilot_could_not_use_is_damaged() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.toml");
    fs_err::write(&file, "fontSize = [not toml").unwrap();
    assert_eq!(crate::errors::diagnose(&file), (file.clone(), "is damaged"));
}

#[test]
fn a_file_or_folder_that_is_not_there_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let gone = dir.path().join("gone").join("work");
    assert_eq!(crate::errors::diagnose(&gone), (gone, "is missing"));
}

/// Every file River Pilot could not use is on one card, once, by its path and a
/// plain reason, never the error; a file that reads again leaves it.
#[tokio::test(flavor = "multi_thread")]
async fn every_file_river_pilot_could_not_use_is_listed_once_on_one_card() -> Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let folder = root.path().join("config");
    fs_err::write(&folder, "preserve config data")?;
    let record = root.path().join("worktree-broken.json");
    fs_err::create_dir(&record)?;
    crate::errors::startup_problem(&core, &folder.join("config.toml"));
    crate::errors::startup_problem(&core, &record);
    crate::errors::startup_problem(&core, &record);
    let cards = || {
        core.state
            .notices
            .lock()
            .iter()
            .filter(|notice| notice.title == crate::errors::STARTUP_PROBLEMS)
            .cloned()
            .collect::<Vec<_>>()
    };
    let shown = cards();
    assert_eq!(shown.len(), 1, "{shown:?}");
    let text = &shown[0].text;
    assert!(
        text.contains(&format!(
            "{} is a file, expected a folder.",
            folder.display()
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "{} is a folder, expected a file.",
            record.display()
        )),
        "{text}"
    );
    assert_eq!(
        text.matches(&*record.to_string_lossy()).count(),
        1,
        "{text}"
    );
    assert!(
        text.contains(
            "River Pilot leaves them as they are. Fix or move them, then restart River Pilot"
        ),
        "{text}"
    );
    Ok(())
}

/// A setup record that is no file stays as it is and goes on the card.
#[tokio::test(flavor = "multi_thread")]
async fn a_setup_record_that_is_a_folder_is_named_on_the_card_and_kept() -> Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let record = root.path().join("worktree-broken.json");
    fs_err::create_dir(&record)?;
    fs_err::write(record.join("keep"), "preserve setup data")?;
    crate::workflow::resume_setups(&core)?;
    assert_eq!(
        fs_err::read_to_string(record.join("keep"))?,
        "preserve setup data"
    );
    let notices = core.state.notices.lock().clone();
    assert!(
        notices
            .iter()
            .any(|notice| notice.title == crate::errors::STARTUP_PROBLEMS
                && notice.text.contains(&format!(
                    "{} is a folder, expected a file.",
                    record.display()
                ))),
        "{notices:?}"
    );
    Ok(())
}

#[tokio::test]
async fn unscoped_and_undeliverable_errors_emit_no_status_bar_event() -> Result<()> {
    #[derive(Default)]
    struct RecordedEvents(Mutex<Vec<(String, Value)>>);

    impl Events for RecordedEvents {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((name.to_owned(), payload));
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let store = Store::open(root.path())?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Config::default(),
        None,
    )?);
    let events = Arc::new(RecordedEvents::default());
    let core = Core::new(state, events.clone(), Arc::new(NoopPlatform));

    crate::errors::report(&core, None, "unscoped background error");
    crate::errors::report(&core, Some("missing-thread"), "thread is gone");
    let err = anyhow::anyhow!("store failure");
    crate::errors::internal(&core, None, "Background task", &err);
    crate::errors::internal(&core, Some("missing-thread"), "Thread task", &err);
    crate::app::report_startup_error(&core, "Startup detail".into());

    let emitted = events.0.lock();
    assert!(
        !emitted.iter().any(|(name, _)| name == "river-pilot-error"),
        "must not emit river-pilot-error to the window: {emitted:?}"
    );
    Ok(())
}

#[tokio::test]
async fn account_readiness_cards_replace_in_place_and_withdraw_by_account() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let card = |account: &str, title: &str, text: &str| crate::errors::Notice {
        open_providers: true,
        account: Some(account.to_owned()),
        ..crate::errors::Notice::new(title, text)
    };
    crate::errors::show(&core, card("chatgpt", "Sign in to ChatGPT", "Signed out."));
    crate::errors::show(
        &core,
        card("chatgpt", "Sign in to ChatGPT again", "Session expired."),
    );
    crate::errors::show(&core, card("other", "Sign in to Other", "Signed out."));
    crate::errors::needs_you(&core, "Unrelated", "Keep this card.");

    let notices = core.state.notices.lock().clone();
    assert_eq!(notices.len(), 3, "{notices:?}");
    assert_eq!(notices[0].title, "Sign in to ChatGPT again");
    assert_eq!(notices[0].account.as_deref(), Some("chatgpt"));
    assert_eq!(notices[1].account.as_deref(), Some("other"));
    assert_eq!(notices[2].title, "Unrelated");

    crate::errors::withdraw_account(&core, "chatgpt");
    let left = core.state.notices.lock().clone();
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(left.iter().all(|n| n.account.as_deref() != Some("chatgpt")));
    Ok(())
}

#[test]
fn notice_account_field_is_backwards_compatible_both_ways() -> Result<()> {
    // New reader deserializes a notice written before `account` / `openProviders` existed.
    let legacy = json!({
        "id": "n-legacy",
        "title": "Sign in to ChatGPT",
        "text": "Sign in under Settings → Providers."
    });
    let parsed: crate::errors::Notice = serde_json::from_value(legacy)?;
    assert_eq!(parsed.id, "n-legacy");
    assert!(!parsed.open_providers);
    assert_eq!(parsed.account, None);

    // New notice serializes `account`, and an older reader ignoring unknown fields accepts it.
    let notice = crate::errors::Notice {
        open_providers: true,
        account: Some("chatgpt".to_owned()),
        ..crate::errors::Notice::new("Sign in to ChatGPT again", "Your ChatGPT session expired.")
    };
    let wire = serde_json::to_value(&notice)?;
    assert_eq!(wire["account"], "chatgpt");
    assert_eq!(wire["openProviders"], true);

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct OlderNotice {
        id: String,
        title: String,
        text: String,
    }
    let older: OlderNotice = serde_json::from_value(wire.clone())?;
    assert_eq!(older.id, notice.id);
    assert_eq!(older.title, notice.title);
    assert_eq!(older.text, notice.text);

    // Round-trip preserves `account`.
    let round_tripped: crate::errors::Notice = serde_json::from_value(wire)?;
    assert_eq!(round_tripped, notice);
    Ok(())
}

#[tokio::test]
async fn emitted_notice_snapshots_stay_ordered_across_concurrent_withdrawal_and_show() -> Result<()>
{
    use std::sync::{
        Barrier,
        atomic::{AtomicBool, Ordering},
    };

    struct BlockingSink {
        hold_next_emit: AtomicBool,
        entered: Arc<Barrier>,
        release: Arc<Barrier>,
        emitted: Mutex<Vec<Vec<crate::errors::Notice>>>,
    }
    impl Events for BlockingSink {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            if name == "river-pilot-notices" {
                let snapshot: Vec<crate::errors::Notice> = serde_json::from_value(payload)?;
                if self.hold_next_emit.swap(false, Ordering::SeqCst) {
                    self.entered.wait();
                    self.release.wait();
                }
                self.emitted.lock().push(snapshot);
            }
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let sink = Arc::new(BlockingSink {
        hold_next_emit: AtomicBool::new(false),
        entered: entered.clone(),
        release: release.clone(),
        emitted: Mutex::new(Vec::new()),
    });
    let state = Arc::new(State::new(
        Install {
            root: root.path().to_path_buf(),
            resource_dir: root.path().to_path_buf(),
            system_config_dir: root.path().to_path_buf(),
            version: "0.1.0-test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, sink.clone(), Arc::new(NoopPlatform));
    let tag = "status:hosted";

    // Seed an initial card.
    crate::errors::show(
        &core,
        crate::errors::Notice {
            open_providers: true,
            account: Some(tag.to_owned()),
            ..crate::errors::Notice::new("Old pause", "Old.")
        },
    );
    sink.emitted.lock().clear();

    // Arm the sink so Thread A's withdrawal emit pauses inside `core.emit`,
    // simulating a delayed withdrawal event while Thread B concurrently
    // publishes a brand-new refusal card.
    sink.hold_next_emit.store(true, Ordering::SeqCst);
    let core_withdraw = core.clone();
    let withdraw_thread = std::thread::spawn(move || {
        crate::errors::withdraw_account(&core_withdraw, tag);
    });
    // Wait until Thread A is inside `core.emit` with its empty snapshot.
    entered.wait();

    // Thread B mutates `notices` to publish the new refusal card (not blocked
    // by `notices.lock()` because `emit_notices` released it!), then waits on
    // `notices_publisher` to emit strictly after Thread A finishes.
    let core_show = core.clone();
    let show_thread = std::thread::spawn(move || {
        crate::errors::show(
            &core_show,
            crate::errors::Notice {
                open_providers: true,
                account: Some(tag.to_owned()),
                ..crate::errors::Notice::new("New refusal", "Blocked.")
            },
        );
    });
    // Wait deterministically until Thread B has written the new card into
    // `core.state.notices` while Thread A is still paused in `core.emit`.
    while core.state.notices.lock().is_empty() {
        std::thread::yield_now();
    }

    // Release Thread A's delayed emit and join both threads.
    release.wait();
    withdraw_thread.join().expect("withdraw thread finished");
    show_thread.join().expect("show thread finished");

    let emitted = sink.emitted.lock().clone();
    assert!(emitted.len() >= 2, "{emitted:?}");
    let last = emitted.last().expect("final emitted snapshot");
    assert_eq!(
        last.len(),
        1,
        "delayed withdrawal snapshot must never overwrite a newer refusal card: {emitted:?}"
    );
    assert_eq!(last[0].title, "New refusal");
    Ok(())
}
