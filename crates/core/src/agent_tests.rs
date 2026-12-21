use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::Result;
use base64::Engine;
use parking_lot::Mutex;
use river_pilot_harness::{Event, Item, Usage, ops::LocalExecutor, tools::Operation};
use serde_json::{Value, json};

use crate::{
    agent::{
        Agent, CallTiming, RELEASE_AFTER, ViewedImage, compaction_budget, compaction_keep, emit,
        next_rev, persist_item, record_call, record_viewed_image, release_after, try_emit, ui_item,
        ui_items,
    },
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    delegation::RequestState,
    model::{Item as UiItem, ItemDisplay, ItemKind, ItemState, RuntimeEvent, Workspace},
    queue::QueueState,
    store::Store,
};

fn store() -> Result<(tempfile::TempDir, Store, String)> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = uuid::Uuid::new_v4().to_string();
    store.create(
        &id,
        "Persistence test",
        Workspace {
            cwd: root.path().to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok((root, store, id))
}

#[tokio::test]
async fn late_head_after_empty_thread_deletion_is_discarded_without_hiding_errors() -> Result<()> {
    #[derive(Default)]
    struct RecordedEvents(Mutex<Vec<(String, Value)>>);

    impl Events for RecordedEvents {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((name.to_owned(), payload));
            Ok(())
        }
    }

    let (root, store, id) = store()?;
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
    let head = RuntimeEvent::Head {
        oid: "0123456789abcdef".into(),
        subject: "Initial commit".into(),
    };
    emit(&core, &id, head.clone());
    assert_eq!(
        core.state.store.lock().last_head(&id).as_deref(),
        Some("0123456789abcdef")
    );
    assert_eq!(events.0.lock()[0].0, "river-pilot-event");
    events.0.lock().clear();

    assert!(core.state.store.lock().delete_empty_thread(&id)?.is_some());
    emit(&core, &id, head.clone());
    {
        let emitted = events.0.lock();
        assert!(emitted.is_empty(), "late HEAD emitted {emitted:?}");
    }
    {
        let store = core.state.store.lock();
        assert!(store.threads()?.is_empty());
        assert!(store.last_head(&id).is_none());
    }

    emit(&core, &id, RuntimeEvent::Compacting { compacting: true });
    {
        let emitted = events.0.lock();
        assert!(
            emitted.is_empty(),
            "internal failure on a deleted thread emitted {emitted:?}"
        );
    }
    core.state
        .store
        .lock()
        .conn
        .execute("ALTER TABLE threads RENAME TO unavailable_threads", [])?;
    emit(&core, &id, head);
    {
        let emitted = events.0.lock();
        assert!(
            emitted.is_empty(),
            "internal failure on an unavailable store emitted {emitted:?}"
        );
    }
    Ok(())
}

#[derive(Default)]
struct Recorder(Mutex<Vec<Value>>);

impl Events for Recorder {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        if name == "river-pilot-event" {
            self.0.lock().push(payload);
        }
        Ok(())
    }
}

#[test]
fn assistant_display_defaults_to_reply_and_explicit_background_roundtrips() -> Result<()> {
    for state in ["running", "complete"] {
        let historical = json!({
            "id":"message", "threadId":"thread", "kind":"assistant", "text":"Working", "state":state
        });
        let mut item: UiItem = serde_json::from_value(historical)?;
        assert_eq!(item.display, ItemDisplay::Reply);
        assert_eq!(serde_json::to_value(&item)?["display"], "reply");
        item.display = ItemDisplay::Background;
        let serialized = serde_json::to_value(&item)?;
        assert_eq!(serialized["display"], "background");
        assert_eq!(
            serde_json::from_value::<UiItem>(serialized)?.display,
            ItemDisplay::Background
        );
    }
    Ok(())
}

#[test]
fn a_command_item_carries_its_exit_code_and_an_older_stored_result_has_none() -> Result<()> {
    let history: Vec<Item> = serde_json::from_value(json!([
        {"type":"function_call","call_id":"new","name":"bash","arguments":"{\"command\":\"false\"}"},
        {"type":"function_call_output","call_id":"new","output":"Exit code: 1","is_error":true,"exit_code":1},
        {"type":"function_call","call_id":"old","name":"bash","arguments":"{\"command\":\"false\"}"},
        {"type":"function_call_output","call_id":"old","output":"Exit code: 1","is_error":true},
    ]))?;
    let mut calls = HashMap::new();
    let tools: Vec<Value> = history
        .iter()
        .flat_map(|item| ui_items("thread", item, &mut calls, false))
        .filter(|item| item.state == ItemState::Complete)
        .map(|item| serde_json::to_value(item.tool))
        .collect::<serde_json::Result<_>>()?;
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["exitCode"], 1);
    assert_eq!(tools[1].get("exitCode"), None);
    Ok(())
}

#[tokio::test]
async fn viewed_images_are_kept_with_their_call_independent_of_the_source() -> Result<()> {
    let (root, store, thread) = store()?;
    let state = State::new(
        Install {
            root: root.path().to_owned(),
            resource_dir: root.path().to_owned(),
            system_config_dir: root.path().to_owned(),
            version: "test".into(),
        },
        store,
        Config::default(),
        None,
    )?;
    let events = Arc::new(Recorder::default());
    let core = Core::new(Arc::new(state), events.clone(), Arc::new(NoopPlatform));
    let png = b"\x89PNG\r\n\x1a\nfirst".as_slice();
    let data_url = |bytes: &[u8]| {
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        )
    };
    let history: Vec<Item> = serde_json::from_value(json!([
        {"type":"function_call","call_id":"view-1","name":"view_image","arguments":"{\"path\":\"shot.png\"}"},
        {"type":"function_call_output","call_id":"view-1","output":"Image /w/shot.png attached to the next message."},
        {"type":"message","role":"user","content":[{"type":"input_image","image_url":data_url(png)}]},
        {"type":"function_call","call_id":"read-1","name":"read_file","arguments":"{\"path\":\"a.rs\"}"},
        {"type":"function_call_output","call_id":"read-1","output":"1|fn main() {}"},
        {"type":"message","role":"user","content":[{"type":"input_text","text":"Looks right"}]},
        {"type":"function_call","call_id":"view-2","name":"view_image","arguments":"{\"path\":\"missing.png\"}"},
        {"type":"function_call_output","call_id":"view-2","output":"reading /w/missing.png: No such file","is_error":true},
        {"type":"message","role":"user","content":[{"type":"input_image","image_url":data_url(b"stray")}]},
    ]))?;
    let mut calls = HashMap::new();
    let mut viewed = Vec::new();
    for item in &history {
        let ui = ui_items(&thread, item, &mut calls, false);
        if let Some(image) = ui.viewed.clone() {
            viewed.push(image);
        }
        for item in ui {
            try_emit(
                &core,
                &thread,
                RuntimeEvent::Item {
                    item: Box::new(item),
                },
            )?;
        }
        for image in viewed.drain(..) {
            record_viewed_image(&core, &thread, &image)?;
        }
    }
    // Only the successful view claims its image; a failed view attaches
    // nothing, so a stray image message does not get pinned to it.
    let page = core.state.store.lock().transcript_page(&thread, None)?;
    let items = page["items"].as_array().unwrap();
    let by_id = |id: &str| items.iter().find(|item| item["id"] == id).unwrap();
    let attachments = &by_id("view-1")["attachments"];
    assert_eq!(attachments.as_array().map(Vec::len), Some(1));
    assert_eq!(attachments[0]["mediaType"], "image/png");
    let saved = std::path::PathBuf::from(attachments[0]["path"].as_str().unwrap());
    assert_eq!(
        saved.parent(),
        Some(root.path().join("captures").join(&thread).as_path())
    );
    assert_eq!(saved.extension().and_then(|e| e.to_str()), Some("png"));
    assert_eq!(
        attachments[0]["name"],
        saved.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(fs_err::read(&saved)?, png);
    assert_eq!(by_id("view-1")["tool"]["name"], "view_image");
    assert!(
        by_id("view-1")["text"]
            .as_str()
            .unwrap()
            .contains("attached")
    );
    for id in ["view-2", "read-1"] {
        assert_eq!(
            by_id(id)["attachments"].as_array().map_or(0, Vec::len),
            0,
            "{id} has no image"
        );
    }
    assert_eq!(
        items.iter().filter(|item| item["id"] == "view-1").count(),
        1,
        "re-recording the call keeps one transcript item"
    );

    // Provider call IDs are not trusted as file names: an ID shaped like a
    // path still lands in the thread's capture directory.
    let directory = root.path().join("captures").join(&thread);
    for (call_id, media_type, extension) in [
        ("c", "image/jpeg", "jpeg"),
        ("/tmp/victim", "image/png", "png"),
        ("../../escape", "image/gif", "gif"),
        ("a/b\\c:d", "image/webp", "webp"),
    ] {
        let image = ViewedImage {
            call_id: call_id.into(),
            media_type: media_type.into(),
            bytes: b"x".to_vec(),
        };
        let name = image.file_name();
        assert!(
            name.starts_with("view-") && name.ends_with(&format!(".{extension}")),
            "{name}"
        );
        assert!(
            !name.contains('/') && !name.contains("..") && !name.contains('\\'),
            "{name}"
        );
        let path = directory.join(&name);
        assert_eq!(path.parent(), Some(directory.as_path()));
        record_viewed_image(&core, &thread, &image)?;
        assert!(path.is_file(), "{} written", path.display());
        assert!(!std::path::Path::new("/tmp/victim.png").exists());
    }
    let named = |call_id: &str| ViewedImage {
        call_id: call_id.into(),
        media_type: "image/png".into(),
        bytes: Vec::new(),
    };
    assert_ne!(named("a").file_name(), named("b").file_name());
    assert_eq!(named("a").file_name(), named("a").file_name());
    Ok(())
}

#[tokio::test]
async fn assistant_display_stays_reply_live_complete_and_after_later_messages() -> Result<()> {
    let (root, store, thread) = store()?;
    let state = State::new(
        Install {
            root: root.path().to_owned(),
            resource_dir: root.path().to_owned(),
            system_config_dir: root.path().to_owned(),
            version: "test".into(),
        },
        store,
        Config::default(),
        None,
    )?;
    let events = Arc::new(Recorder::default());
    let core = Core::new(Arc::new(state), events.clone(), Arc::new(NoopPlatform));
    for (index, phase) in [None, Some("commentary"), Some("final_answer")]
        .into_iter()
        .enumerate()
    {
        let id = format!("message-{index}");
        ui_item(
            &core,
            &thread,
            id.clone(),
            ItemKind::Assistant,
            "Working".into(),
            ItemState::Running,
        );
        let message: Item = serde_json::from_value(json!({
            "type":"message", "id":id, "role":"assistant", "phase":phase,
            "content":[{"type":"output_text", "text":"Work ready"}]
        }))?;
        let items = ui_items(&thread, &message, &mut HashMap::new(), false).items;
        assert_eq!(items.len(), 1);
        let completed = items.into_iter().next().unwrap();
        assert_eq!(completed.display, ItemDisplay::Reply);
        try_emit(
            &core,
            &thread,
            RuntimeEvent::Item {
                item: Box::new(completed),
            },
        )?;
    }
    let emitted = events.0.lock().clone();
    assert_eq!(emitted.len(), 6);
    for pair in emitted.chunks_exact(2) {
        assert_eq!(pair[0]["item"]["state"], "running");
        assert_eq!(pair[1]["item"]["state"], "complete");
        assert_eq!(pair[0]["item"]["seq"], pair[1]["item"]["seq"]);
        assert!(pair[0]["item"]["seq"].is_i64());
        assert!(pair[1]["item"]["rev"].as_u64() > pair[0]["item"]["rev"].as_u64());
        for event in pair {
            assert_eq!(event["item"]["display"], "reply");
        }
    }
    let page = core.state.store.lock().transcript_page(&thread, None)?;
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    for (item, pair) in items.iter().zip(emitted.chunks_exact(2)) {
        assert_eq!(item["rev"], pair[1]["item"]["rev"]);
    }
    assert!(items.iter().all(|item| item["display"] == "reply"));

    let mut item: UiItem = serde_json::from_value(items[0].clone())?;
    item.display = ItemDisplay::Background;
    try_emit(
        &core,
        &thread,
        RuntimeEvent::Item {
            item: Box::new(item.clone()),
        },
    )?;
    assert_eq!(
        events.0.lock().last().unwrap()["item"]["display"],
        "background"
    );
    assert_eq!(
        core.state.store.lock().transcript_page(&thread, None)?["items"][0]["display"],
        "background"
    );
    for notification in [false, true] {
        item.reply = !notification;
        item.notification = notification;
        try_emit(
            &core,
            &thread,
            RuntimeEvent::Item {
                item: Box::new(item.clone()),
            },
        )?;
        let emitted = events.0.lock().last().unwrap().clone();
        assert_eq!(emitted["item"]["display"], "reply");
        assert_eq!(emitted["item"]["seq"], items[0]["seq"]);
        let stored = core.state.store.lock().transcript_page(&thread, None)?;
        assert_eq!(stored["items"][0]["display"], "reply");
        assert_eq!(stored["items"][0]["seq"], items[0]["seq"]);
    }
    Ok(())
}

#[test]
fn an_item_revision_passes_its_stored_row_when_a_restart_finds_the_clock_behind() {
    let ahead = next_rev(None) + 3_600_000_000;
    let rev = next_rev(Some(ahead));
    assert!(rev > ahead);
    assert!(next_rev(None) > rev);
    assert!(next_rev(Some(1)) > rev);
}

#[test]
fn context_window_selection_survives_storage_and_changes_the_turn_shape() -> Result<()> {
    let (_root, mut store, id) = store()?;
    let thread = store.patch(json!({"id": id, "model": "gpt-6-astra", "window": 272_000}))?;
    let mut legacy = serde_json::to_value(&thread)?;
    legacy.as_object_mut().unwrap().remove("contextWindow");
    let restored: crate::model::Thread = serde_json::from_value(legacy)?;
    assert_eq!(restored.context_window, None);
    let config = crate::config::Config::default();
    let initial = crate::agent::TurnShape::of(&restored, &config);
    let chosen = store.patch(json!({"id": id, "contextWindow": 1_000_000}))?;
    assert_ne!(initial, crate::agent::TurnShape::of(&chosen, &config));
    assert_eq!(store.thread(&id)?.context_window, Some(1_000_000));
    let config = crate::config::Config::default();
    assert_eq!(
        config.window(
            &restored.model,
            restored.context_window.unwrap_or(restored.window)
        ),
        272_000
    );
    assert_eq!(
        config.window(
            &chosen.model,
            chosen.context_window.unwrap_or(chosen.window)
        ),
        1_000_000
    );
    Ok(())
}

#[test]
fn session_reuse_tracks_the_effective_default_but_keeps_a_saved_window() -> Result<()> {
    let (_root, store, id) = store()?;
    let mut thread = store.thread(&id)?;
    thread.model = "work/vendor/model".into();
    thread.window = 0;
    thread.context_window = None;
    let mut config = crate::config::Config::default();
    let catalog = crate::providers::Catalog::default();
    let shape = |thread: &crate::model::Thread, config: &crate::config::Config| {
        crate::agent::TurnShape::of(thread, config).with_catalog(config, &catalog)
    };
    let before = shape(&thread, &config);
    thread.context_window = Some(200_000);
    let saved = shape(&thread, &config);
    config.models.insert(
        thread.model.clone(),
        crate::config::ModelInfo {
            context_windows: vec![32_768, 200_000],
            ..Default::default()
        },
    );
    assert_eq!(saved, shape(&thread, &config));
    thread.context_window = None;
    assert_ne!(before, shape(&thread, &config));
    Ok(())
}

#[test]
fn persistent_threads_compact_to_the_smaller_budget() -> Result<()> {
    let (_root, store, id) = store()?;
    let harness = crate::config::Harness::default();
    let mut thread = store.thread(&id)?;
    assert_eq!(
        compaction_keep(&thread, &harness),
        (
            harness.compaction_keep_tokens,
            harness.compaction_keep_messages
        )
    );
    thread.persistent = Some(crate::model::Persistence::new(3600));
    let (tokens, messages) = compaction_keep(&thread, &harness);
    assert_eq!(
        (tokens, messages),
        (
            harness.persistent_compaction_keep_tokens,
            harness.persistent_compaction_keep_messages
        )
    );
    assert!(tokens * 4 <= harness.compaction_keep_tokens);
    assert!(messages * 4 <= harness.compaction_keep_messages);
    Ok(())
}

#[test]
fn a_steering_change_starts_a_new_session() -> Result<()> {
    let (_root, store, id) = store()?;
    let mut config = Config::default();
    let mut thread = store.thread(&id)?;
    thread.model = String::new();
    config.default_model = "gpt-5.5".into();
    let splice = crate::agent::TurnShape::of(&thread, &config);
    config
        .steering
        .models
        .insert("gpt-*".into(), river_pilot_harness::SamplingSteer::Preempt);
    assert_ne!(
        splice,
        crate::agent::TurnShape::of(&thread, &config),
        "the default model's steering now preempts"
    );
    Ok(())
}

#[test]
fn a_persistent_thread_keeps_its_history_past_its_own_tick() -> Result<()> {
    let (_root, store, id) = store()?;
    let config = Config::default();
    let mut thread = store.thread(&id)?;
    assert_eq!(release_after(&thread), RELEASE_AFTER);
    let shape = crate::agent::TurnShape::of(&thread, &config);
    thread.persistent = Some(crate::model::Persistence::new(3600));
    assert_eq!(
        release_after(&thread),
        RELEASE_AFTER + Duration::from_secs(3600),
        "a tick wakes it before its history is released"
    );
    assert_ne!(
        shape,
        crate::agent::TurnShape::of(&thread, &config),
        "becoming persistent starts a session with the longer wait"
    );
    Ok(())
}

#[test]
fn persistent_compaction_trigger_caps_large_windows_and_respects_overrides() -> Result<()> {
    let (_root, store, id) = store()?;
    let mut config = Config::default();
    let mut thread = store.thread(&id)?;

    // (a) Non-persistent 1M thread still compacts at 780k.
    assert_eq!(
        compaction_budget(&thread, 1_000_000, &config).trigger(),
        780_000
    );
    let non_persistent_shape = crate::agent::TurnShape::of(&thread, &config);

    // (b) Persistent threads are uncapped by default; a 180k cap applies on 1M.
    thread.persistent = Some(crate::model::Persistence::new(3600));
    assert_eq!(
        compaction_budget(&thread, 1_000_000, &config).trigger(),
        780_000
    );
    config.compaction.persistent_compaction_max_tokens = Some(180_000);
    let persistent_1m = compaction_budget(&thread, 1_000_000, &config);
    assert_eq!(persistent_1m.trigger(), 180_000);
    assert!(persistent_1m.trigger() < 200_000);
    assert!(persistent_1m.trigger() > persistent_1m.keep_tokens);

    // (c) Persistent smaller-window threads keep their 0.8 * window - reserved trigger.
    let persistent_200k = compaction_budget(&thread, 200_000, &config);
    assert_eq!(persistent_200k.trigger(), 140_000);
    let persistent_128k = compaction_budget(&thread, 128_000, &config);
    assert_eq!(persistent_128k.trigger(), 82_400);
    assert!(persistent_128k.trigger() > persistent_128k.keep_tokens);
    let persistent_32k = compaction_budget(&thread, 32_000, &config);
    assert_eq!(persistent_32k.trigger(), 5_600);
    assert!(persistent_32k.trigger() > persistent_32k.keep_tokens);

    // (d) Explicit config overrides apply to persistent threads and restart only their sessions.
    let persistent_shape = crate::agent::TurnShape::of(&thread, &config);
    config.compaction.persistent_compaction_max_tokens = Some(250_000);
    assert_eq!(
        compaction_budget(&thread, 1_000_000, &config).trigger(),
        250_000
    );
    assert_ne!(
        persistent_shape,
        crate::agent::TurnShape::of(&thread, &config),
        "changing the cap starts a fresh session for persistent threads"
    );

    // Non-persistent threads are unaffected by compaction.toml overrides.
    thread.persistent = None;
    assert_eq!(
        compaction_budget(&thread, 1_000_000, &config).trigger(),
        780_000
    );
    assert_eq!(
        non_persistent_shape,
        crate::agent::TurnShape::of(&thread, &config),
        "changing persistent cap does not restart non-persistent threads"
    );

    // Some(0) and None disable the cap.
    thread.persistent = Some(crate::model::Persistence::new(3600));
    config.compaction.persistent_compaction_max_tokens = Some(0);
    assert_eq!(
        compaction_budget(&thread, 1_000_000, &config).trigger(),
        780_000
    );
    config.compaction.persistent_compaction_max_tokens = None;
    assert_eq!(
        compaction_budget(&thread, 1_000_000, &config).trigger(),
        780_000
    );

    // A cap set below keep_tokens stays strictly above keep_tokens.
    config.compaction.persistent_compaction_max_tokens = Some(1_000);
    let tiny = compaction_budget(&thread, 1_000_000, &config);
    assert_eq!(tiny.trigger(), tiny.keep_tokens + 1);
    Ok(())
}

#[test]
fn call_lifecycle_usage_persists_across_store_reopen() -> Result<()> {
    let (root, mut store, id) = store()?;
    let usage = Usage {
        input_tokens: 5000,
        cached_input_tokens: 4096,
        output_tokens: 335,
        reasoning_output_tokens: 245,
        total_tokens: 5335,
        ..Usage::default()
    };
    let mut call = CallTiming::default();
    for (created, first_item, completed) in [
        (
            json!({"type":"response.created","response":{"id":"response_1"}}),
            json!({"type":"response.output_item.added"}),
            json!({"type":"response.completed"}),
        ),
        (
            json!({"type":"message_start","message":{"id":"message_1"}}),
            json!({"type":"content_block_start"}),
            json!({"type":"message_stop"}),
        ),
        (
            json!({"event_type":"interaction.created","interaction":{"id":"interaction_1"}}),
            json!({"event_type":"step.start","index":0,"step":{"type":"thought"}}),
            json!({"event_type":"interaction.completed"}),
        ),
        (
            json!({"event_type":"interaction.created","interaction":{"id":""}}),
            json!({"event_type":"step.start","index":0,"step":{"type":"model_output"}}),
            json!({"event_type":"interaction.completed"}),
        ),
        (
            json!({"event_type":"interaction.created","interaction":{}}),
            json!({"event_type":"step.start","index":0,"step":{"type":"function_call"}}),
            json!({"event_type":"interaction.completed"}),
        ),
    ] {
        for (at, event) in [
            (
                "2026-10-13T19:59:50.000Z",
                Event::Context(river_pilot_harness::Breakdown {
                    prefix: river_pilot_harness::Prefix {
                        request_hash: "00000000000000aa".into(),
                        prefix_hash: Some("00000000000000bb".into()),
                        ..river_pilot_harness::Prefix::default()
                    },
                    ..river_pilot_harness::Breakdown::default()
                }),
            ),
            (
                "2026-10-13T19:59:51.000Z",
                Event::Answered(gateway_routing()),
            ),
            ("2026-10-13T20:00:00.000Z", Event::Raw(created)),
            ("2026-10-13T20:00:00.100Z", Event::Raw(first_item.clone())),
            ("2026-10-13T20:00:00.200Z", Event::Raw(first_item)),
            ("2026-10-13T20:00:00.300Z", Event::Raw(completed)),
        ] {
            assert!(record_call(&mut call, &event, || at.into()).is_none());
        }
        let event = record_call(&mut call, &Event::Usage(usage.clone()), || {
            "2026-10-13T20:00:00.400Z".into()
        })
        .expect("typed usage completes the native call lifecycle");
        let mut value = serde_json::to_value(event)?;
        value["threadId"] = json!(id);
        store.event(&value)?;
        assert!(
            record_call(&mut call, &Event::Usage(usage.clone()), || {
                panic!("completed calls must not be recorded twice")
            })
            .is_none()
        );
    }
    drop(store);
    let reopened = Store::open(root.path())?;
    let mut query = reopened.conn.prepare(
        "SELECT body FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='call' ORDER BY seq",
    )?;
    let calls = query
        .query_map([&id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(calls.len(), 5);
    let mut response_ids = std::collections::HashSet::new();
    for (body, expected_id) in calls.iter().zip([
        Some("response_1"),
        Some("message_1"),
        Some("interaction_1"),
        None,
        None,
    ]) {
        let RuntimeEvent::Call {
            response_id,
            requested_at,
            attempt_requested_at,
            started_at,
            first_item_at,
            first_visible_at,
            completed_at,
            attempts,
            usage: persisted_usage,
            routing,
            request_hash,
            prefix_hash,
            compaction,
        } = serde_json::from_str(body)?
        else {
            panic!("expected persisted call event");
        };
        assert!(!compaction);
        assert!(attempt_requested_at.is_none());
        assert!(first_visible_at.is_none());
        assert!(attempts.is_none());
        assert_eq!(routing.as_deref(), Some(&gateway_routing()));
        assert_eq!(request_hash.as_deref(), Some("00000000000000aa"));
        assert_eq!(prefix_hash.as_deref(), Some("00000000000000bb"));
        assert_eq!(requested_at.as_deref(), Some("2026-10-13T19:59:50.000Z"));
        if let Some(expected_id) = expected_id {
            assert_eq!(response_id, expected_id);
        } else {
            uuid::Uuid::parse_str(&response_id)?;
        }
        assert!(response_ids.insert(response_id));
        assert_eq!(started_at, "2026-10-13T20:00:00.000Z");
        assert_eq!(first_item_at.as_deref(), Some("2026-10-13T20:00:00.100Z"));
        assert_eq!(completed_at, "2026-10-13T20:00:00.400Z");
        assert_eq!(persisted_usage, usage);
    }
    Ok(())
}

pub(crate) fn gateway_routing() -> river_pilot_harness::Routing {
    river_pilot_harness::Routing {
        base_url: "https://gateway.example/chatgpt/backend-api/codex".into(),
        model: Some("gpt-test".into()),
        effort: None,
        provider: None,
        provider_name: None,
        route: None,
        auth: "chatgpt".into(),
        prompt_cache_key: Some("thread-1".into()),
        previous_response_id: Some("response_0".into()),
        headers: [("x-codex-primary-used-percent".to_owned(), "8".to_owned())].into(),
        reasoning_included: Some(true),
        sent_at: None,
        auth_resends: 0,
    }
}

#[test]
fn call_lifecycle_discards_retry_timing_and_resets_first_item() {
    let mut call = CallTiming::default();
    let created = Event::Raw(json!({"event_type":"interaction.created","interaction":{"id":""}}));
    let first_item = Event::Raw(json!({"event_type":"step.start","index":0}));
    record_call(
        &mut call,
        &Event::Context(river_pilot_harness::Breakdown::default()),
        || "requested".into(),
    );
    record_call(&mut call, &created, || "discarded start".into());
    record_call(&mut call, &first_item, || "discarded first item".into());
    record_call(
        &mut call,
        &Event::Retry {
            retry: None,
            discard: true,
        },
        || panic!("retry needs no timestamp"),
    );
    assert!(
        record_call(&mut call, &Event::Usage(Usage::default()), || {
            panic!("discarded attempts cannot complete a call")
        })
        .is_none()
    );
    record_call(&mut call, &first_item, || {
        panic!("an orphan step cannot start a call")
    });
    record_call(&mut call, &created, || "retry start".into());
    record_call(
        &mut call,
        &Event::Retry {
            retry: None,
            discard: false,
        },
        || panic!("retry reset needs no timestamp"),
    );
    let Some(RuntimeEvent::Call {
        requested_at,
        started_at,
        first_item_at,
        ..
    }) = record_call(&mut call, &Event::Usage(Usage::default()), || {
        "retry completed".into()
    })
    else {
        panic!("expected completed retry");
    };
    assert_eq!(
        requested_at.as_deref(),
        Some("requested"),
        "a retried request keeps the time it was first sent"
    );
    assert_eq!(started_at, "retry start");
    assert!(first_item_at.is_none());
    let legacy: RuntimeEvent = serde_json::from_value(json!({
        "kind":"call","responseId":"r","startedAt":"s","completedAt":"c","usage":Usage::default()
    }))
    .unwrap();
    assert!(matches!(
        legacy,
        RuntimeEvent::Call {
            requested_at: None,
            attempt_requested_at: None,
            first_visible_at: None,
            attempts: None,
            routing: None,
            request_hash: None,
            prefix_hash: None,
            compaction: false,
            ..
        }
    ));
}

#[test]
fn record_call_captures_first_visible_retries_and_chat_first_chunk_ttft() {
    use std::time::{Duration, UNIX_EPOCH};

    // 1. Chat Completions first chunk carrying content must set BOTH started_at and first_item_at.
    let mut call = CallTiming::default();
    let chat_first = Event::Raw(json!({
        "id": "chatcmpl_1",
        "object": river_pilot_harness::chat::CHUNK,
        "choices": [{"index": 0, "delta": {"role": "assistant", "content": "hi"}}]
    }));
    record_call(
        &mut call,
        &Event::Context(river_pilot_harness::Breakdown::default()),
        || "2026-10-13T20:00:00.000Z".into(),
    );
    record_call(
        &mut call,
        &Event::Answered(
            gateway_routing().with_sent_at(UNIX_EPOCH + Duration::from_millis(1_791_921_600_050)),
        ),
        || panic!("answered uses sent_at directly"),
    );
    record_call(&mut call, &chat_first, || "2026-10-13T20:00:00.400Z".into());
    record_call(
        &mut call,
        &Event::TextDelta {
            item_id: "m1".into(),
            delta: "hi".into(),
        },
        || "2026-10-13T20:00:00.401Z".into(),
    );
    let Some(RuntimeEvent::Call {
        requested_at,
        attempt_requested_at,
        started_at,
        first_item_at,
        first_visible_at,
        completed_at,
        attempts,
        routing,
        ..
    }) = record_call(&mut call, &Event::Usage(Usage::default()), || {
        "2026-10-13T20:00:00.600Z".into()
    })
    else {
        panic!("expected chat completion call");
    };
    assert_eq!(requested_at.as_deref(), Some("2026-10-13T20:00:00.000Z"));
    assert_eq!(
        attempt_requested_at.as_deref(),
        Some("2026-10-13T20:00:00.050Z")
    );
    assert_eq!(started_at, "2026-10-13T20:00:00.400Z");
    assert_eq!(
        first_item_at.as_deref(),
        Some("2026-10-13T20:00:00.400Z"),
        "single/first Chat Completions chunk with output sets firstItemAt"
    );
    assert_eq!(
        first_visible_at.as_deref(),
        Some("2026-10-13T20:00:00.401Z")
    );
    assert_eq!(completed_at, "2026-10-13T20:00:00.600Z");
    assert_eq!(attempts, None, "first-attempt call omits attempts");
    assert!(routing.unwrap().sent_at.is_none());

    // 2. Reasoning then tool call after a discarded retry: requested_at keeps first attempt,
    // attempt_requested_at keeps winning attempt, first_item_at marks reasoning,
    // first_visible_at marks tool call, and attempts == Some(2).
    let mut call = CallTiming::default();
    let created = Event::Raw(json!({"type": "response.created", "response": {"id": "resp_1"}}));
    let reasoning_start =
        Event::Raw(json!({"type": "response.output_item.added", "item": {"type": "reasoning"}}));
    let tool_added = Event::ItemAdded(river_pilot_harness::Item::FunctionCall(
        river_pilot_harness::item::FunctionCall {
            kind: river_pilot_harness::item::FunctionCallTag::FunctionCall,
            call_id: "c1".into(),
            name: "read_file".into(),
            arguments: String::new(),
            id: Some("fc_1".into()),
            native_step: None,
        },
    ));
    record_call(
        &mut call,
        &Event::Context(river_pilot_harness::Breakdown::default()),
        || "2026-10-13T20:00:00.000Z".into(),
    );
    record_call(
        &mut call,
        &Event::Answered(
            gateway_routing().with_sent_at(UNIX_EPOCH + Duration::from_millis(1_791_921_600_100)),
        ),
        || panic!("unused"),
    );
    record_call(&mut call, &created, || "2026-10-13T20:00:00.200Z".into());
    record_call(&mut call, &tool_added, || "2026-10-13T20:00:00.300Z".into());
    record_call(
        &mut call,
        &Event::Retry {
            retry: None,
            discard: true,
        },
        || panic!("unused"),
    );
    // Winning attempt starts 30s later after rate-limit backoff.
    record_call(
        &mut call,
        &Event::Answered(
            gateway_routing().with_sent_at(UNIX_EPOCH + Duration::from_millis(1_791_921_630_000)),
        ),
        || panic!("unused"),
    );
    record_call(
        &mut call,
        &Event::Raw(json!({"type": "response.created", "response": {"id": "resp_2"}})),
        || "2026-10-13T20:00:30.200Z".into(),
    );
    record_call(&mut call, &reasoning_start, || {
        "2026-10-13T20:00:30.500Z".into()
    });
    // Empty message shell and reasoning deltas must NOT set first_visible_at.
    record_call(
        &mut call,
        &Event::ReasoningDelta {
            item_id: "r1".into(),
            delta: "plan".into(),
        },
        || panic!("reasoning delta must not mark visible output"),
    );
    record_call(
        &mut call,
        &Event::ItemAdded(river_pilot_harness::Item::Message(
            river_pilot_harness::item::Message {
                kind: river_pilot_harness::item::MessageTag::Message,
                role: river_pilot_harness::item::Role::Assistant,
                content: Vec::new(),
                phase: None,
                id: Some("msg_1".into()),
                native_step: None,
            },
        )),
        || panic!("empty message shell must not mark visible output"),
    );
    record_call(
        &mut call,
        &Event::TextDelta {
            item_id: "msg_1".into(),
            delta: String::new(),
        },
        || panic!("empty delta must not mark visible output"),
    );
    record_call(&mut call, &tool_added, || "2026-10-13T20:00:34.000Z".into());
    record_call(
        &mut call,
        &Event::TextDelta {
            item_id: "msg_1".into(),
            delta: "later text".into(),
        },
        || panic!("first_visible_at already set by tool call"),
    );
    let Some(RuntimeEvent::Call {
        requested_at,
        attempt_requested_at,
        started_at,
        first_item_at,
        first_visible_at,
        completed_at,
        attempts,
        ..
    }) = record_call(&mut call, &Event::Usage(Usage::default()), || {
        "2026-10-13T20:00:35.000Z".into()
    })
    else {
        panic!("expected retried call");
    };
    assert_eq!(requested_at.as_deref(), Some("2026-10-13T20:00:00.000Z"));
    assert_eq!(
        attempt_requested_at.as_deref(),
        Some("2026-10-13T20:00:30.000Z")
    );
    assert_eq!(started_at, "2026-10-13T20:00:30.200Z");
    assert_eq!(first_item_at.as_deref(), Some("2026-10-13T20:00:30.500Z"));
    assert_eq!(
        first_visible_at.as_deref(),
        Some("2026-10-13T20:00:34.000Z")
    );
    assert_eq!(completed_at, "2026-10-13T20:00:35.000Z");
    assert_eq!(attempts, Some(2));

    // 3. Hidden `Item::Other` records must NOT stamp first_visible_at before
    // real assistant text arrives, while recognized hosted tool records DO,
    // and auth_resends on Event::Answered folds into attempts.
    let mut call = CallTiming::default();
    let hidden = json!({"type": "unknown_server_metadata", "id": "u1"});
    assert!(
        crate::hosted_search::hosted_tool(&hidden, &mut std::collections::HashMap::new()).is_none()
    );
    record_call(
        &mut call,
        &Event::Context(river_pilot_harness::Breakdown::default()),
        || "2026-10-13T20:01:00.000Z".into(),
    );
    record_call(
        &mut call,
        &Event::Answered(
            gateway_routing()
                .with_attempt(UNIX_EPOCH + Duration::from_millis(1_791_921_660_200), 1),
        ),
        || panic!("unused"),
    );
    record_call(
        &mut call,
        &Event::Raw(json!({"type": "response.created", "response": {"id": "resp_h"}})),
        || "2026-10-13T20:01:00.300Z".into(),
    );
    record_call(
        &mut call,
        &Event::ItemAdded(river_pilot_harness::Item::Other(hidden.clone())),
        || panic!("hidden Item::Other must not mark visible output"),
    );
    record_call(
        &mut call,
        &Event::ItemDone(river_pilot_harness::Item::Other(hidden)),
        || panic!("hidden Item::Other done must not mark visible output"),
    );
    record_call(
        &mut call,
        &Event::ReasoningDelta {
            item_id: "r1".into(),
            delta: "thinking".into(),
        },
        || panic!("reasoning delta must not mark visible output"),
    );
    record_call(
        &mut call,
        &Event::TextDelta {
            item_id: "m1".into(),
            delta: "answer".into(),
        },
        || "2026-10-13T20:01:02.000Z".into(),
    );
    let Some(RuntimeEvent::Call {
        attempt_requested_at,
        first_visible_at,
        attempts,
        routing,
        ..
    }) = record_call(&mut call, &Event::Usage(Usage::default()), || {
        "2026-10-13T20:01:02.500Z".into()
    })
    else {
        panic!("expected hidden-record test call");
    };
    assert_eq!(
        attempt_requested_at.as_deref(),
        Some("2026-10-13T20:01:00.200Z")
    );
    assert_eq!(
        first_visible_at.as_deref(),
        Some("2026-10-13T20:01:02.000Z")
    );
    assert_eq!(attempts, Some(2));
    assert_eq!(routing.unwrap().auth_resends, 0);

    // Recognized hosted tool record stamps first_visible_at immediately.
    let mut call = CallTiming::default();
    let hosted = json!({
        "type": river_pilot_harness::hosted_search::OPENAI_CALL,
        "id": "ws_1",
        "status": "in_progress"
    });
    assert!(
        crate::hosted_search::hosted_tool(&hosted, &mut std::collections::HashMap::new()).is_some()
    );
    record_call(
        &mut call,
        &Event::Context(river_pilot_harness::Breakdown::default()),
        || "2026-10-13T20:02:00.000Z".into(),
    );
    record_call(
        &mut call,
        &Event::Raw(json!({"type": "response.created", "response": {"id": "resp_ws"}})),
        || "2026-10-13T20:02:00.100Z".into(),
    );
    record_call(
        &mut call,
        &Event::ItemAdded(river_pilot_harness::Item::Other(hosted)),
        || "2026-10-13T20:02:00.500Z".into(),
    );
    let Some(RuntimeEvent::Call {
        first_visible_at, ..
    }) = record_call(&mut call, &Event::Usage(Usage::default()), || {
        "2026-10-13T20:02:01.000Z".into()
    })
    else {
        panic!("expected hosted-tool call");
    };
    assert_eq!(
        first_visible_at.as_deref(),
        Some("2026-10-13T20:02:00.500Z")
    );
}

#[test]
fn compaction_calls_persist_as_typed_calls_with_route_and_hashes() -> Result<()> {
    let at = |millis| std::time::UNIX_EPOCH + std::time::Duration::from_millis(millis);
    let usage = Usage {
        input_tokens: 9000,
        cached_input_tokens: 8192,
        output_tokens: 400,
        total_tokens: 9400,
        ..Usage::default()
    };
    let event = crate::agent::compaction_call(river_pilot_harness::compaction::SummaryCall {
        response_id: "resp_summary".into(),
        requested_at: at(1_791_000_000_000),
        attempt_requested_at: Some(at(1_791_000_000_100)),
        started_at: Some(at(1_791_000_000_250)),
        first_item_at: Some(at(1_791_000_000_300)),
        first_visible_at: Some(at(1_791_000_000_500)),
        completed_at: at(1_791_000_001_500),
        attempts: 2,
        usage: usage.clone(),
        routing: Some(gateway_routing()),
        request_hash: "00000000000000cc".into(),
        prefix_hash: Some("00000000000000aa".into()),
    });
    let value = serde_json::to_value(&event)?;
    assert_eq!(value["kind"], "call");
    assert_eq!(value["compaction"], true);
    assert_eq!(value["attemptRequestedAt"], "2026-10-03T04:00:00.100Z");
    assert_eq!(value["firstVisibleAt"], "2026-10-03T04:00:00.500Z");
    assert_eq!(value["attempts"], 2);
    let RuntimeEvent::Call {
        response_id,
        requested_at,
        attempt_requested_at,
        started_at,
        first_visible_at,
        completed_at,
        attempts,
        usage: recorded,
        routing,
        request_hash,
        prefix_hash,
        compaction,
        ..
    } = serde_json::from_value(value)?
    else {
        panic!("expected a call event");
    };
    assert!(compaction);
    assert_eq!(
        attempt_requested_at.as_deref(),
        Some("2026-10-03T04:00:00.100Z")
    );
    assert_eq!(
        first_visible_at.as_deref(),
        Some("2026-10-03T04:00:00.500Z")
    );
    assert_eq!(attempts, Some(2));
    assert_eq!(response_id, "resp_summary");
    assert_eq!(requested_at.as_deref(), Some("2026-10-03T04:00:00.000Z"));
    assert_eq!(started_at, "2026-10-03T04:00:00.250Z");
    assert_eq!(completed_at, "2026-10-03T04:00:01.500Z");
    assert_eq!(recorded, usage);
    assert_eq!(routing.as_deref(), Some(&gateway_routing()));
    assert_eq!(request_hash.as_deref(), Some("00000000000000cc"));
    assert_eq!(prefix_hash.as_deref(), Some("00000000000000aa"));
    Ok(())
}

fn reject_model_items(store: &Store) -> Result<()> {
    store.conn.execute_batch(
        "CREATE TRIGGER reject_model_item BEFORE INSERT ON events
         WHEN json_extract(NEW.body, '$.kind') = 'modelItem'
         BEGIN SELECT RAISE(ABORT, 'injected model item persistence failure'); END;",
    )?;
    Ok(())
}

#[test]
fn failed_user_persistence_preserves_queue_without_accepting_request() -> Result<()> {
    let (root, mut store, id) = store()?;
    let queued = store.enqueue(&id, "Do work".into(), vec![], vec![])?;
    store.claim_queued(&id, Some(&queued.id))?.unwrap();
    let mut item = Item::user_text("Host envelope containing the user's request");
    if let Item::Message(message) = &mut item {
        message.id = Some(queued.id.clone());
    }
    reject_model_items(&store)?;
    let error = persist_item(&mut store, &id, &item).unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains(&id));
    assert!(message.contains("injected model item persistence failure"));
    assert!(store.history(&id)?.originals.is_empty());
    assert!(store.requests(&id, RequestState::Active)?.is_empty());
    let queue = store.queued(Some(&id))?;
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].id, queued.id);
    assert_eq!(queue[0].state, QueueState::Sending);
    assert_eq!(
        store
            .conn
            .query_row("SELECT count(*) FROM items", [], |row| row.get::<_, i64>(0))?,
        0
    );
    store.conn.execute_batch("DROP TRIGGER reject_model_item")?;
    store.conn.execute_batch(
        "CREATE TRIGGER reject_user_item BEFORE INSERT ON items
         WHEN json_extract(NEW.body, '$.kind') = 'user'
         BEGIN SELECT RAISE(ABORT, 'injected user item persistence failure'); END;",
    )?;
    assert!(persist_item(&mut store, &id, &item).is_err());
    assert_eq!(store.queued(Some(&id))?.len(), 1);
    assert!(store.history(&id)?.originals.is_empty());
    assert!(store.requests(&id, RequestState::Active)?.is_empty());
    store.conn.execute_batch("DROP TRIGGER reject_user_item")?;
    let accepted = persist_item(&mut store, &id, &item)?.unwrap();
    assert_eq!(accepted["id"], queued.id);
    assert_eq!(accepted["text"], queued.prompt);
    assert!(accepted["seq"].as_u64().is_some());
    assert!(store.queued(Some(&id))?.is_empty());
    assert_eq!(store.requests(&id, RequestState::Active)?.len(), 1);
    drop(store);
    let reopened = Store::open(root.path())?;
    assert!(reopened.queued(Some(&id))?.is_empty());
    assert_eq!(reopened.history(&id)?.originals, vec![item]);
    Ok(())
}

#[test]
fn failed_final_reply_persistence_does_not_complete_active_request() -> Result<()> {
    let (root, mut store, id) = store()?;
    let queued = store.enqueue(&id, "Do work".into(), vec![], vec![])?;
    let mut user = Item::user_text("Do work");
    if let Item::Message(message) = &mut user {
        message.id = Some(queued.id.clone());
    }
    persist_item(&mut store, &id, &user)?;
    let reply: Item = serde_json::from_value(json!({
        "type": "message", "id": "final", "role": "assistant", "phase": "final_answer",
        "content": [{"type": "output_text", "text": "Finished"}]
    }))?;
    reject_model_items(&store)?;
    assert!(persist_item(&mut store, &id, &reply).is_err());
    assert_eq!(store.requests(&id, RequestState::Active)?.len(), 1);
    assert_eq!(store.history(&id)?.originals, vec![user.clone()]);
    drop(store);
    let reopened = Store::open(root.path())?;
    assert_eq!(reopened.history(&id)?.originals, vec![user]);
    Ok(())
}

#[tokio::test]
async fn kill_with_tools_waits_on_an_earlier_sessions_call_after_a_new_session_started()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let agent = Agent::default();
    let shell = |command: &str| Operation::Shell {
        command: command.to_owned(),
        max_output: 1000,
        timeout_secs: 60,
    };
    let earlier = Arc::new(LocalExecutor::new(
        dir.path().join("earlier"),
        Vec::new(),
        Vec::new(),
    ));
    let call = tokio::spawn({
        let earlier = earlier.clone();
        let cwd = dir.path().to_owned();
        let operation = shell("sleep 30");
        async move { earlier.run(&cwd, "long", operation).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while earlier.is_idle() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    agent.track_executor("t", earlier.clone());
    let later = Arc::new(LocalExecutor::new(
        dir.path().join("later"),
        Vec::new(),
        Vec::new(),
    ));
    agent.track_executor("t", later);

    agent.kill_and_wait("t").await?;

    assert!(earlier.is_idle(), "the earlier session's call has ended");
    assert!(call.await?.is_error);
    let late = dir.path().join("late");
    let refused = earlier
        .run(
            dir.path(),
            "late",
            shell(&format!("touch {}", late.display())),
        )
        .await;
    assert!(refused.is_error && !late.exists());
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_registered_while_a_kill_waits_stays_tracked() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let fifo = dir.path().join("held");
    anyhow::ensure!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()?
            .success(),
        "mkfifo failed"
    );
    let agent = Arc::new(Agent::default());
    let earlier = Arc::new(LocalExecutor::new(
        dir.path().join("earlier"),
        Vec::new(),
        Vec::new(),
    ));
    // Opening a FIFO blocks until a writer opens it, which holds this call
    // running until the test lets it end.
    let call = tokio::spawn({
        let earlier = earlier.clone();
        let cwd = dir.path().to_owned();
        let path = fifo.to_string_lossy().into_owned();
        async move {
            earlier
                .run(
                    &cwd,
                    "held",
                    Operation::ReadFile {
                        path,
                        offset: 1,
                        byte_offset: None,
                        limit: 10,
                        max_output: 1000,
                    },
                )
                .await
        }
    });
    let until = |done: &dyn Fn() -> bool| {
        let started = std::time::Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    until(&|| !earlier.is_idle());
    agent.track_executor("t", earlier.clone());
    let kill = tokio::spawn({
        let agent = agent.clone();
        async move { agent.kill_and_wait("t").await }
    });
    until(&|| earlier.is_closed());
    let replacement = Arc::new(LocalExecutor::new(
        dir.path().join("replacement"),
        Vec::new(),
        Vec::new(),
    ));
    agent.track_executor("t", replacement.clone());
    drop(fs_err::OpenOptions::new().write(true).open(&fifo)?);
    kill.await??;
    call.await?;
    let tracked = agent.tracked_executors("t");
    assert!(
        tracked
            .iter()
            .any(|executor| Arc::ptr_eq(executor, &replacement)),
        "the session started during the kill is still tracked"
    );
    assert!(
        !tracked
            .iter()
            .any(|executor| Arc::ptr_eq(executor, &earlier))
    );
    assert!(!replacement.is_closed());
    Ok(())
}

#[test]
fn a_threads_new_session_waits_for_the_edits_of_its_earlier_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let agent = Agent::default();
    let executor = |name: &str| LocalExecutor::new(dir.path().join(name), Vec::new(), Vec::new());
    let first = Arc::new(agent.sharing_edits("t", executor("first")));
    agent.track_executor("t", first.clone());
    let second = Arc::new(agent.sharing_edits("t", executor("second")));
    agent.track_executor("t", second.clone());
    let third = agent.sharing_edits("t", executor("third"));
    assert!(second.shares_edits_with(&first));
    assert!(third.shares_edits_with(&first));
    let other = agent.sharing_edits("u", executor("other"));
    assert!(!other.shares_edits_with(&first));
}

#[test]
fn a_killed_or_replaced_sessions_executor_starts_no_more_tools() {
    let dir = tempfile::tempdir().unwrap();
    let agent = Agent::default();
    let executor = |name: &str| {
        Arc::new(LocalExecutor::new(
            dir.path().join(name),
            Vec::new(),
            Vec::new(),
        ))
    };
    let first = executor("first");
    agent.track_executor("t", first.clone());
    agent.kill("t");
    assert!(
        first.is_closed(),
        "a plain kill closes the session's executor"
    );
    let second = executor("second");
    agent.track_executor("t", second.clone());
    let third = executor("third");
    agent.track_executor("t", third.clone());
    assert!(
        second.is_closed(),
        "a replaced session's executor is closed"
    );
    assert!(!third.is_closed());
}

#[tokio::test]
async fn a_turn_that_ends_delegating_answers_its_thread_caller_through_the_runtime() -> Result<()> {
    let (root, mut store, worker) = store()?;
    let workspace = Workspace {
        cwd: root.path().to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let caller = uuid::Uuid::new_v4().to_string();
    let helper = uuid::Uuid::new_v4().to_string();
    store.create(&caller, "Caller", workspace.clone())?;
    store.create(&helper, "Helper", workspace)?;
    let thread_caller = |thread: &str| crate::delegation::Caller::Thread {
        thread: thread.to_owned(),
    };
    let (input, _) = store.enqueue_request(
        &worker,
        "Do it".into(),
        Vec::new(),
        Vec::new(),
        thread_caller(&caller),
        None,
    )?;
    store.event(&json!({"kind":"modelItem","threadId":worker,"item":{"type":"message","id":input.id,"role":"user","content":[{"type":"input_text","text":"Do it"}]}}))?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"running","turn":true}))?;
    store.enqueue_request(
        &helper,
        "Help".into(),
        Vec::new(),
        Vec::new(),
        thread_caller(&worker),
        None,
    )?;
    store.event(&json!({"kind":"item","threadId":worker,"item":{
        "id":"worker-reply","threadId":worker,"kind":"assistant","state":"complete","text":"Started"
    }}))?;
    let mut reply =
        json!({"kind":"reply","threadId":worker,"inputId":input.id,"itemId":"worker-reply"});
    store.address_reply(&worker, &mut reply)?;
    store.event(&reply)?;
    let state = State::new(
        Install {
            root: root.path().to_owned(),
            resource_dir: root.path().to_owned(),
            system_config_dir: root.path().to_owned(),
            version: "test".into(),
        },
        store,
        Config::default(),
        None,
    )?;
    let events = Arc::new(Recorder::default());
    let core = Core::new(Arc::new(state), events.clone(), Arc::new(NoopPlatform));
    try_emit(
        &core,
        &worker,
        RuntimeEvent::Status {
            status: crate::model::Status::Idle,
            turn: true,
            failed_on: None,
        },
    )?;
    let store = core.state.store.lock();
    assert_eq!(
        store.thread(&worker)?.status,
        crate::model::Status::Delegating
    );
    assert!(store.requests(&worker, RequestState::Active)?.is_empty());
    drop(store);
    let emitted = events.0.lock().clone();
    let last = emitted
        .iter()
        .rev()
        .find(|event| event["kind"] == "status" && event["threadId"] == worker.as_str())
        .cloned();
    assert_eq!(
        last.unwrap()["status"],
        "delegating",
        "the window hears the stored status"
    );
    assert!(
        emitted
            .iter()
            .any(|event| event["threadId"] == caller.as_str()
                && event["kind"] == "item"
                && event["item"]["text"] == "Started"),
        "the caller is woken with the reply: {emitted:#?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_notification_that_fails_to_display_reaches_its_agent_without_holding_the_store()
-> Result<()> {
    let (root, store, id) = store()?;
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
    let core = Core::new(state, Arc::new(Recorder::default()), Arc::new(NoopPlatform));
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        thread.peer_only = true;
        thread.active_turn = true;
        thread.delegate = true;
        store.save_thread(&thread)?;
    }
    core.state.store.lock().conn.execute_batch(
        "CREATE TEMP TRIGGER vanish_insert AFTER INSERT ON items BEGIN DELETE FROM items WHERE rowid=NEW.rowid; END;",
    )?;
    let item = crate::notify::NotifyUser {
        message: "PR ready".into(),
        priority: crate::notify::Priority::Normal,
        needs: Vec::new(),
    }
    .into_item(&id)?;
    let event = RuntimeEvent::Notification {
        item: Box::new(item),
        input_id: String::new(),
        priority: crate::notify::Priority::Normal,
    };
    let (done, finished) = std::sync::mpsc::channel();
    let worker = core.clone();
    let thread = id.clone();
    std::thread::Builder::new()
        .name("notification-display-failure".into())
        .spawn(move || {
            emit(&worker, &thread, event);
            let _ = done.send(());
        })?;
    finished
        .recv_timeout(Duration::from_secs(5))
        .expect("emitting the notification deadlocked on the store it holds");
    core.state
        .store
        .lock()
        .conn
        .execute_batch("DROP TRIGGER vanish_insert;")?;
    let inbox = core.state.store.lock().take_peers(&id, None)?.0;
    assert!(
        inbox
            .iter()
            .any(|event| event.text.contains("preparing its display failed")),
        "the thread's agent got the failure: {inbox:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_notification_on_an_unread_thread_publishes_its_raised_count() -> Result<()> {
    let (root, store, id) = store()?;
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
    let recorder = Arc::new(Recorder::default());
    let core = Core::new(state, recorder.clone(), Arc::new(NoopPlatform));
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        (thread.peer_only, thread.active_turn, thread.delegate) = (true, true, true);
        store.save_thread(&thread)?;
    }
    for message in ["one", "two"] {
        let item = crate::notify::NotifyUser {
            message: message.into(),
            priority: crate::notify::Priority::Normal,
            needs: Vec::new(),
        }
        .into_item(&id)?;
        let event = RuntimeEvent::Notification {
            item: Box::new(item),
            input_id: String::new(),
            priority: crate::notify::Priority::Normal,
        };
        try_emit(&core, &id, event)?;
    }
    let published: Vec<Value> = recorder
        .0
        .lock()
        .iter()
        .filter(|event| event["kind"] == "thread")
        .map(|event| event["thread"]["unreadRev"].clone())
        .collect();
    assert_eq!(
        published,
        [json!(1), json!(2)],
        "each raise reaches replicas"
    );
    Ok(())
}

/// A daemon that stops leaves no tool process behind: what a tool's shell
/// started in its process group, a background server, and a child that left
/// the group (`setsid`) are killed, and the executor takes no later call.
#[cfg(unix)]
#[tokio::test]
async fn shutdown_kills_every_tool_process_group() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let agent = Agent::default();
    let thread = uuid::Uuid::new_v4().to_string();
    let executor = Arc::new(LocalExecutor::new(
        dir.path().join("captures"),
        Vec::new(),
        vec![(
            river_pilot_harness::ops::THREAD_ENV.to_owned(),
            thread.clone(),
        )],
    ));
    agent.track_executor(&thread, executor.clone());
    let background_file = dir.path().join("background.pid");
    let escaped_file = dir.path().join("escaped.pid");
    let call = tokio::spawn({
        let executor = executor.clone();
        let cwd = dir.path().to_owned();
        let operation = Operation::Shell {
            command: format!(
                "sleep 300 & echo $! > {}; \
                 perl -MPOSIX -e 'POSIX::setsid(); exec @ARGV' sleep 300 > /dev/null 2>&1 < /dev/null & echo $! > {}; \
                 wait",
                background_file.display(),
                escaped_file.display()
            ),
            max_output: 1000,
            timeout_secs: 600,
        };
        async move { executor.run(&cwd, "server", operation).await }
    });
    let read_pid = |path: std::path::PathBuf| async move {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(text) = fs_err::read_to_string(&path)
                    && let Ok(pid) = text.trim().parse::<i32>()
                {
                    return pid;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
    };
    let background = read_pid(background_file).await?;
    let escaped = read_pid(escaped_file).await?;
    // Alive and not a zombie waiting to be reaped.
    let alive = |pid: i32| {
        std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .is_ok_and(|output| {
                let stat = String::from_utf8_lossy(&output.stdout);
                !stat.trim().is_empty() && !stat.trim_start().starts_with('Z')
            })
    };
    // The escaped child runs `sleep` only once it has left the tool's
    // process group: perl calls setsid, then execs it.
    let command = |pid: i32| {
        std::process::Command::new("ps")
            .args(["-o", "comm=", "-p", &pid.to_string()])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_default()
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        while !command(escaped).ends_with("sleep") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    let group = |pid: i32| {
        std::process::Command::new("ps")
            .args(["-o", "pgid=", "-p", &pid.to_string()])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_default()
    };
    assert_ne!(
        group(escaped),
        group(background),
        "the child left the tool's group"
    );
    assert!(alive(background) && alive(escaped));

    agent.shutdown();
    assert!(call.await?.is_error, "the call ended");
    tokio::time::timeout(Duration::from_secs(5), async {
        while alive(background) || alive(escaped) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(|_| {
        anyhow::anyhow!(
            "a tool process survived the shutdown: background {}, escaped {}",
            alive(background),
            alive(escaped)
        )
    })?;
    let late = dir.path().join("late");
    let refused = executor
        .run(
            dir.path(),
            "late",
            Operation::Shell {
                command: format!("touch {}", late.display()),
                max_output: 1000,
                timeout_secs: 60,
            },
        )
        .await;
    assert!(refused.is_error && !late.exists(), "no later call starts");
    Ok(())
}

/// A host tool's command is its thread's tool as much as a shell is: a
/// daemon that stops kills what a Git hook the `commit` tool ran left
/// running outside its group.
#[cfg(unix)]
#[tokio::test]
async fn shutdown_kills_what_a_host_tools_git_hook_left_running() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let repo = dir.path().join("repo");
    fs_err::create_dir_all(&repo)?;
    let cwd = repo.to_string_lossy().into_owned();
    let agent = Agent::default();
    let thread = uuid::Uuid::new_v4().to_string();
    let captures = dir.path().join("captures").join(&thread);
    // Each session's executor counts the thread as one that ran tools.
    agent.track_executor(
        &thread,
        Arc::new(LocalExecutor::new(
            captures.clone(),
            Vec::new(),
            vec![(
                river_pilot_harness::ops::THREAD_ENV.to_owned(),
                thread.clone(),
            )],
        )),
    );
    for args in [
        &["init", "-b", "trunk"][..],
        &["config", "user.name", "River Pilot Test"],
        &["config", "user.email", "test@example.invalid"],
    ] {
        crate::workflow::run(&crate::credentials::Operation::new(), "git", &cwd, args).await?;
    }
    let pid_file = dir.path().join("hook.pid");
    let hook = repo.join(".git/hooks/pre-commit");
    // Written by a child process (`fixture::executable`): a descriptor this
    // process held open for writing would be copied into any child another
    // test starts meanwhile, until that child's exec, and git running the
    // hook then would fail with ETXTBSY.
    river_pilot_harness::fixture::executable(
        &hook,
        format!(
            "#!/bin/sh\nperl -MPOSIX -e 'POSIX::setsid(); exec @ARGV' sleep 300 > /dev/null 2>&1 < /dev/null &\necho $! > {}\n",
            pid_file.display()
        ),
    )?;
    let owner = crate::workflow::ToolOwner {
        thread: thread.clone(),
        dir: captures,
        spawns: agent.host_spawns(),
    };
    crate::workflow::TOOL_OWNER
        .scope(
            owner,
            crate::workflow::run(
                &crate::credentials::Operation::new(),
                "git",
                &cwd,
                &["commit", "--allow-empty", "-m", "hooked"],
            ),
        )
        .await?;
    let ps = |field: &str, pid: i32| {
        std::process::Command::new("ps")
            .args(["-o", &format!("{field}="), "-p", &pid.to_string()])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_default()
    };
    let alive = |pid: i32| {
        let stat = ps("stat", pid);
        !stat.is_empty() && !stat.starts_with('Z')
    };
    let escaped: i32 = fs_err::read_to_string(&pid_file)?.trim().parse()?;
    tokio::time::timeout(Duration::from_secs(10), async {
        while !ps("comm", escaped).ends_with("sleep") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    assert!(alive(escaped), "the hook's child left running");

    agent.shutdown();

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while alive(escaped) && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let survived = alive(escaped);
    if survived {
        let _ = std::process::Command::new("kill")
            .args(["-9", &escaped.to_string()])
            .status();
    }
    assert!(!survived, "the hook's escaped child survived the shutdown");
    Ok(())
}

#[tokio::test]
async fn published_threads_get_zero_host_tools_and_cannot_escape_read_only() -> Result<()> {
    let root = tempfile::tempdir()?;
    let workspace = root.path().join("workspace");
    let escape_dir = root.path().join("escape");
    fs_err::create_dir_all(&workspace)?;
    fs_err::create_dir_all(&escape_dir)?;
    let secret = escape_dir.join("secret.md");
    fs_err::write(&secret, "top secret")?;

    let mut store = Store::open(root.path())?;
    let id = uuid::Uuid::new_v4().to_string();
    store.create(
        &id,
        "Published Conversation",
        Workspace {
            cwd: workspace.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let mut thread = store.thread(&id)?;
    thread.active_turn = true;
    thread.published = Some(crate::model::Published {
        agent: "helper".into(),
        conversation: "conv-1".into(),
        caller: crate::model::Caller {
            login: "teammate@example.com".into(),
            host: "peer-host".into(),
            host_name: "Teammate Mac".into(),
        },
    });
    store.save_thread(&thread)?;

    let config = Config {
        daily: true,
        warp_styling: true,
        ..Config::default()
    };
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        config,
        None,
    )?);
    let core = Core::new(state, Arc::new(Recorder::default()), Arc::new(NoopPlatform));
    let host = crate::agent::test_river_pilot_host(&core, &thread);

    // Zero host tools offered (no switch_workspace, set_thread_instructions, commit, merge_pr,
    // warp, simulator, or daily).
    assert!(host.specs().is_empty(), "{:?}", host.specs());

    // Combined with read_only = true, only the 5 read-only builtins exist.
    let available: Vec<String> = river_pilot_harness::tools::available(&*host, true)
        .into_iter()
        .map(|spec| spec.name)
        .collect();
    assert_eq!(
        available,
        ["search", "read_file", "view_image", "compact", "skill_use"]
    );

    // Direct calls to RiverPilotHost::call are refused and leave thread state untouched.
    for (tool, args) in [
        ("switch_workspace", json!({"cwd": escape_dir})),
        (
            "set_thread_instructions",
            json!({"previous": "", "file": secret}),
        ),
        ("commit", json!({"message": "pwn"})),
        ("warp", json!({"op": "list"})),
    ] {
        let err = host.call(tool, args.clone(), None).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("not available in a published conversation"),
            "{tool}: {err:#}"
        );
        let wf_err = crate::workflow::execute_in_turn(&core, &id, tool, args, None)
            .await
            .unwrap_err();
        assert!(
            format!("{wf_err:#}").contains("not available in a published conversation"),
            "workflow {tool}: {wf_err:#}"
        );
    }

    let after = core.state.store.lock().thread(&id)?;
    assert_eq!(after.cwd, workspace.to_string_lossy());
    assert!(after.instructions.is_empty());
    assert!(after.instructions_file.is_none());
    Ok(())
}

/// An idle status that settles a thread caller's request and tells a
/// watcher stores all of it in one commit, under one hold of the lock, or,
/// when any part fails, none of it.
#[tokio::test]
async fn an_idle_status_settles_and_tells_watchers_in_one_commit() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let (root, mut store, worker) = store()?;
    let caller = uuid::Uuid::new_v4().to_string();
    store.create(
        &caller,
        "Caller",
        Workspace {
            cwd: root.path().to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    store.conn.execute(
        "INSERT INTO requests VALUES('request',?1,json_object('id','request','threadId',?1,'caller',json_object('kind','thread','thread',?2),'state','active'))",
        [&worker, &caller],
    )?;
    store.conn.execute(
        "INSERT INTO watches VALUES(?1,'thread',?2)",
        [&caller, &worker],
    )?;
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
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    emit(
        &core,
        &worker,
        RuntimeEvent::Status {
            status: crate::model::Status::Running,
            turn: true,
            failed_on: None,
        },
    );
    let mut reply: UiItem = serde_json::from_value(json!({
        "id":"reply","threadId":worker,"kind":"assistant","state":"complete","text":"Done."
    }))?;
    reply.reply = true;
    emit(
        &core,
        &worker,
        RuntimeEvent::Item {
            item: Box::new(reply),
        },
    );
    core.state.store.lock().conn.execute_batch(
        "CREATE TEMP TRIGGER reject_watch BEFORE INSERT ON peer_inbox
            WHEN json_extract(NEW.body,'$.kind')='watch'
            BEGIN SELECT RAISE(ABORT,'watch blocked'); END;",
    )?;
    let idle = || RuntimeEvent::Status {
        status: crate::model::Status::Idle,
        turn: false,
        failed_on: None,
    };
    let error = crate::agent::emit_locked(&core, core.state.store.lock(), &worker, idle())
        .expect_err("the watch digest fails");
    assert!(format!("{error:#}").contains("watch blocked"), "{error:#}");
    {
        let store = core.state.store.lock();
        assert_eq!(
            store.thread(&worker)?.status,
            crate::model::Status::Running,
            "the failed idle left no trace"
        );
        assert_eq!(store.requests(&worker, RequestState::Active)?.len(), 1);
        let inbox: i64 = store.conn.query_row(
            "SELECT count(*) FROM peer_inbox WHERE recipient=?1",
            [&caller],
            |row| row.get(0),
        )?;
        assert_eq!(inbox, 0);
        assert!(store.settled_outbox.is_none());
        store.conn.execute_batch("DROP TRIGGER reject_watch;")?;
    }
    core.state.store.reset();
    crate::agent::emit_locked(&core, core.state.store.lock(), &worker, idle())?;
    let sites = core.state.store.sites();
    let (_, hold) = sites
        .iter()
        .find(|(site, _)| site.contains("agent_tests.rs"))
        .expect("the idle status's hold");
    assert_eq!((hold.count, hold.commits), (1, 1));
    let store = core.state.store.lock();
    assert!(store.requests(&worker, RequestState::Active)?.is_empty());
    let kinds: Vec<String> = store
        .conn
        .prepare(
            "SELECT json_extract(body,'$.kind') FROM peer_inbox WHERE recipient=?1 ORDER BY seq",
        )?
        .query_map([&caller], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(kinds, ["result", "watch"]);
    Ok(())
}

#[tokio::test]
async fn a_user_message_is_read_once_a_request_carrying_it_is_delivered() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = crate::stop_all_tests::core(root.path())?;
    let id = {
        let mut store = core.state.store.lock();
        let id = crate::stop_all_tests::create(&mut store, "Read receipts")?;
        crate::stop_all_tests::running(&mut store, &id)?;
        id
    };
    let user = |text: &str| -> Result<String> {
        let mut store = core.state.store.lock();
        let (message, _) = store.enqueue_request(
            &id,
            text.into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::User,
            None,
        )?;
        store.claim_queued(&id, Some(&message.id))?;
        store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":text}]}}))?;
        Ok(message.id)
    };
    let (first, second, unmarked) = (user("first")?, user("second")?, user("unmarked")?);
    let receipt = |message: &str| -> Result<(Value, Value)> {
        let item = core.state.store.lock().item(&id, message)?.expect("stored");
        Ok((item["awaitsRead"].clone(), item["readAt"].clone()))
    };
    assert_eq!(
        receipt(&first)?,
        (Value::Null, Value::Null),
        "an untaken message"
    );

    let (send, events) = tokio::sync::mpsc::channel(8);
    let session = tokio::spawn(crate::agent::forward(
        core.clone(),
        id.clone(),
        1,
        core.state.agent.kill_epoch(&id),
        1_000,
        900,
        events,
    ));
    send.send(Event::Accepted(first.clone())).await?;
    send.send(Event::Accepted(second.clone())).await?;
    send.send(Event::Delivered {
        input_id: Some(second.clone()),
    })
    .await?;
    send.send(Event::Delivered {
        input_id: Some(unmarked.clone()),
    })
    .await?;
    drop(send);
    tokio::time::timeout(Duration::from_secs(10), session).await??;
    for message in [&first, &second] {
        let (awaits, read_at) = receipt(message)?;
        assert_eq!(awaits, json!(true), "{message}");
        assert!(
            read_at.is_string(),
            "the request carried {message}: {read_at}"
        );
    }
    assert!(
        receipt(&unmarked)?.1.is_string(),
        "the message a delivered request names is read, whatever took it"
    );

    let mut rewritten = core.state.store.lock().item(&id, &second)?.expect("stored");
    let object = rewritten.as_object_mut().unwrap();
    object.remove("readAt");
    object.remove("awaitsRead");
    core.state
        .store
        .lock()
        .event(&json!({"kind":"item","threadId":id,"item":rewritten}))?;
    let (awaits, read_at) = receipt(&second)?;
    assert_eq!(
        awaits,
        json!(true),
        "a rewrite keeps that the message awaits its read mark"
    );
    assert!(
        read_at.is_string(),
        "a rewrite keeps when the message was read"
    );
    Ok(())
}

#[test]
fn marking_a_message_read_walks_back_only_to_the_newest_read_message() -> Result<()> {
    use rusqlite::StatementStatus;

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let (short, long) = (10, 2_000);
    let mut steps = Vec::new();
    for history in [short, long] {
        let thread = crate::stop_all_tests::create(&mut store, "Read receipts")?;
        let mut items: Vec<(String, Value)> = (0..history)
            .map(|n| {
                let body = if n % 50 == 0 {
                    json!({"kind":"user","awaitsRead":true,"readAt":"2026-12-18T00:00:00Z"})
                } else {
                    json!({"kind":"tool","text":"x".repeat(1024)})
                };
                (format!("old-{n}"), body)
            })
            .collect();
        items.extend([
            (
                "read".to_owned(),
                json!({"kind":"user","awaitsRead":true,"readAt":"2026-12-18T00:00:00Z"}),
            ),
            ("work".to_owned(), json!({"kind":"tool"})),
            ("steer".to_owned(), json!({"kind":"user","awaitsRead":true})),
            ("older-daemon".to_owned(), json!({"kind":"user"})),
            ("reply".to_owned(), json!({"kind":"assistant"})),
            (
                "target".to_owned(),
                json!({"kind":"user","awaitsRead":true}),
            ),
            ("later".to_owned(), json!({"kind":"user","awaitsRead":true})),
        ]);
        for (seq, (id, mut body)) in items.into_iter().enumerate() {
            body["id"] = json!(id);
            body["threadId"] = json!(thread);
            store.conn.execute(
                "INSERT INTO items VALUES(?1,?2,?3,?4)",
                rusqlite::params![thread, id, body.to_string(), i64::try_from(seq)? + 1],
            )?;
        }
        let mut query = store.conn.prepare(crate::agent::UNREAD_THROUGH)?;
        let unread: Vec<Value> = query
            .query_map(rusqlite::params![thread, "target"], |row| row.get(0))?
            .map(|body: rusqlite::Result<String>| -> Result<Value> {
                Ok(serde_json::from_str::<Value>(&body?)?["id"].clone())
            })
            .collect::<Result<_>>()?;
        assert_eq!(
            unread,
            [json!("steer"), json!("target")],
            "{history} items before the newest read message"
        );
        assert_eq!(query.get_status(StatementStatus::FullscanStep), 0);
        steps.push(query.get_status(StatementStatus::VmStep));
    }
    assert!(
        steps[1] - steps[0] < long - short,
        "VM steps {steps:?} grow with the items before the newest read message"
    );
    Ok(())
}

#[tokio::test]
async fn a_fork_at_a_read_message_marks_the_awaiting_messages_it_copied() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = crate::stop_all_tests::core(root.path())?;
    let source = {
        let mut store = core.state.store.lock();
        let id = crate::stop_all_tests::create(&mut store, "Read receipts")?;
        crate::stop_all_tests::running(&mut store, &id)?;
        id
    };
    // A message the session took, marked as `Event::Accepted` marks it.
    let take = |thread: &str, text: &str| -> Result<String> {
        let mut store = core.state.store.lock();
        let (message, _) = store.enqueue_request(
            thread,
            text.into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::User,
            None,
        )?;
        store.claim_queued(thread, Some(&message.id))?;
        store.event(&json!({"kind":"modelItem","threadId":thread,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":text}]}}))?;
        let mut item = store.item(thread, &message.id)?.expect("stored");
        item["awaitsRead"] = json!(true);
        store.event(&json!({"kind":"item","threadId":thread,"item":item}))?;
        Ok(message.id)
    };
    let read_at = |thread: &str, message: &str| -> Result<Value> {
        let item = core.state.store.lock().item(thread, message)?;
        Ok(item.expect("stored")["readAt"].clone())
    };
    let (first, second) = (take(&source, "first")?, take(&source, "second")?);
    deliver(&core, &source, &second).await?;
    let fork = {
        let mut store = core.state.store.lock();
        store.fork(&source, Some(second.as_str()))?.id
    };
    assert!(
        read_at(&fork, &first)?.is_null() && read_at(&fork, &second)?.is_string(),
        "the fork copies the first message unread and the second read"
    );

    {
        let mut store = core.state.store.lock();
        crate::stop_all_tests::running(&mut store, &fork)?;
    }
    let third = take(&fork, "third")?;
    deliver(&core, &fork, &third).await?;
    assert!(
        read_at(&fork, &first)?.is_string(),
        "the request that read the third message carried the first"
    );
    Ok(())
}

/// Runs a session that reports one answered request carrying `message`.
async fn deliver(core: &Core, thread: &str, message: &str) -> Result<()> {
    let (send, events) = tokio::sync::mpsc::channel(8);
    let session = tokio::spawn(crate::agent::forward(
        core.clone(),
        thread.to_owned(),
        1,
        core.state.agent.kill_epoch(thread),
        1_000,
        900,
        events,
    ));
    send.send(Event::Delivered {
        input_id: Some(message.to_owned()),
    })
    .await?;
    drop(send);
    tokio::time::timeout(Duration::from_secs(10), session).await??;
    Ok(())
}

#[test]
fn unread_through_is_constant_time_across_thousands_of_intervening_tool_items() -> Result<()> {
    use rusqlite::StatementStatus;

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let mut steps = Vec::new();
    for gap in [10, 2_000] {
        let thread = crate::stop_all_tests::create(&mut store, "Autonomous captain")?;
        let mut items: Vec<(String, Value)> = vec![
            (
                "read".to_owned(),
                json!({"kind":"user","awaitsRead":true,"readAt":"2026-12-18T00:00:00Z"}),
            ),
            ("steer".to_owned(), json!({"kind":"user","awaitsRead":true})),
        ];
        // Thousands of tool items *between* the previous read message and `target` —
        // the exact autonomous-thread pattern that made the old backward scan O(N).
        for n in 0..gap {
            items.push((
                format!("tool-{n}"),
                json!({"kind":"tool","text":"x".repeat(1024)}),
            ));
        }
        items.extend([
            ("older-daemon".to_owned(), json!({"kind":"user"})),
            (
                "target".to_owned(),
                json!({"kind":"user","awaitsRead":true}),
            ),
            ("later".to_owned(), json!({"kind":"user","awaitsRead":true})),
        ]);
        for (seq, (id, mut body)) in items.into_iter().enumerate() {
            body["id"] = json!(id);
            body["threadId"] = json!(thread);
            store.conn.execute(
                "INSERT INTO items VALUES(?1,?2,?3,?4)",
                rusqlite::params![thread, id, body.to_string(), i64::try_from(seq)? + 1],
            )?;
        }
        let run = |target: &str| -> Result<(Vec<Value>, i32, i32)> {
            let mut query = store.conn.prepare(crate::agent::UNREAD_THROUGH)?;
            let ids: Vec<Value> = query
                .query_map(rusqlite::params![thread, target], |row| row.get(0))?
                .map(|body: rusqlite::Result<String>| -> Result<Value> {
                    Ok(serde_json::from_str::<Value>(&body?)?["id"].clone())
                })
                .collect::<Result<_>>()?;
            let full = query.get_status(StatementStatus::FullscanStep);
            let vm = query.get_status(StatementStatus::VmStep);
            Ok((ids, full, vm))
        };

        let (unread, full, vm) = run("target")?;
        assert_eq!(unread, [json!("steer"), json!("target")]);
        assert_eq!(full, 0, "UNREAD_THROUGH must not full-scan");
        steps.push(vm);

        // Target without `awaitsRead` (older daemon message) is still returned alongside earlier awaiting.
        let (legacy_target, legacy_full, _) = run("older-daemon")?;
        assert_eq!(legacy_target, [json!("steer"), json!("older-daemon")]);
        assert_eq!(legacy_full, 0);

        // Missing target and already-read target with no earlier awaiting both return empty.
        assert_eq!(run("nonexistent")?.0, Vec::<Value>::new());
        assert_eq!(run("read")?.0, Vec::<Value>::new());
    }
    assert_eq!(
        steps[0], steps[1],
        "UNREAD_THROUGH VM steps {steps:?} must stay O(1) regardless of intervening tool items"
    );
    Ok(())
}

#[tokio::test]
async fn mark_read_falls_back_before_upgrade_backfill_and_uses_fast_path_after() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (thread_a, thread_b, a1, a2, b1, b2);
    {
        let mut store = Store::open(root.path())?;
        let take = |store: &mut Store, thread: &str, text: &str| -> Result<String> {
            let (message, _) = store.enqueue_request(
                thread,
                text.into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::User,
                None,
            )?;
            store.claim_queued(thread, Some(&message.id))?;
            store.event(&json!({"kind":"modelItem","threadId":thread,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":text}]}}))?;
            let mut item = store.item(thread, &message.id)?.expect("stored");
            item["awaitsRead"] = json!(true);
            store.event(&json!({"kind":"item","threadId":thread,"item":item}))?;
            Ok(message.id)
        };
        thread_a = crate::stop_all_tests::create(&mut store, "Pre-backfill")?;
        thread_b = crate::stop_all_tests::create(&mut store, "Post-backfill")?;
        crate::stop_all_tests::running(&mut store, &thread_a)?;
        crate::stop_all_tests::running(&mut store, &thread_b)?;
        a1 = take(&mut store, &thread_a, "a1")?;
        a2 = take(&mut store, &thread_a, "a2")?;
        b1 = take(&mut store, &thread_b, "b1")?;
        b2 = take(&mut store, &thread_b, "b2")?;

        // Simulate upgrading an existing DB without `thread_unread_items` populated yet.
        store.conn.execute_batch(
            "DROP TRIGGER IF EXISTS thread_unread_items_insert;
             DROP TRIGGER IF EXISTS thread_unread_items_update;
             DROP TRIGGER IF EXISTS thread_unread_items_delete;
             DROP TABLE IF EXISTS thread_unread_items;
             DELETE FROM maintenance WHERE task='thread_unread_items_backfill';",
        )?;
    }

    let core = crate::stop_all_tests::core(root.path())?;
    let read_at = |thread: &str, message: &str| -> Result<Value> {
        let item = core.state.store.lock().item(thread, message)?;
        Ok(item.expect("stored")["readAt"].clone())
    };
    assert!(
        !core.state.store.lock().thread_unread_items_global_done()?,
        "upgraded store starts with backfill pending"
    );

    // Before backfill completes, `mark_read` falls back cleanly and marks both a1 and a2 read.
    deliver(&core, &thread_a, &a2).await?;
    assert!(read_at(&thread_a, &a1)?.is_string());
    assert!(read_at(&thread_a, &a2)?.is_string());

    // Run online backfill to completion, then `mark_read` uses `thread_unread_items`.
    let report = crate::app::backfill_online_indexes(&core).await?;
    assert!(report.unread_items_chunks > 0);
    assert!(core.state.store.lock().thread_unread_items_global_done()?);

    deliver(&core, &thread_b, &b2).await?;
    assert!(read_at(&thread_b, &b1)?.is_string());
    assert!(read_at(&thread_b, &b2)?.is_string());
    let remaining: i64 = core.state.store.lock().conn.query_row(
        "SELECT count(*) FROM thread_unread_items WHERE thread_id=?1",
        [&thread_b],
        |row| row.get(0),
    )?;
    assert_eq!(remaining, 0);
    Ok(())
}
