use std::{
    collections::BTreeMap,
    ffi::OsStr,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use notify::RecursiveMode;
use serde_json::json;

use river_pilot_harness::{Auto, Credential};

use crate::config::{
    Config, Editor, EnterAction, Host, Hosts, StatusBar, WorktreeLocation, load,
    managed_worktree_directory, patch_file, patch_file_where,
};

#[test]
fn missing_file_loads_defaults_without_writing_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let config = load(&path).unwrap();
    assert!(!path.exists());
    assert_eq!(config.default_model, "claude-opus-5-5");
    assert_eq!(config.default_effort, "high");
    assert_eq!(config.keys["new_thread"], "mod+n");
    assert_eq!(config.keybindings.bindings["send"], ["enter", "cmd+enter"]);
    assert!(config.keybindings.errors.is_empty());
    assert!(config.worktrees.branch_prefix.ends_with('/'));
    assert!(!config.layout.mirror);
    assert_eq!(config.editor.font_size, 11.0);
    assert_eq!(config.editor.line_height, 1.1);
    assert_eq!(config.policy.shell, Auto::Auto);
}

#[test]
fn chat_typography_is_independent_and_keeps_legacy_config_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let sidecar = dir.path().join("chat.toml");
    assert_eq!(load(&path).unwrap().chat.font_size, 14.0);
    assert!(!sidecar.exists());
    fs_err::write(&path, "[editor]\nfontSize = 12.5\nlineHeight = 1.25\n").unwrap();
    let original = fs_err::read(&path).unwrap();
    for size in [8.0, 16.5, 32.0] {
        let config = patch_file(&path, json!({"chat": {"fontSize": size}})).unwrap();
        assert_eq!(config.chat.font_size, size);
        assert_eq!(load(&path).unwrap().chat.font_size, size);
        assert_eq!(json!(config)["chat"]["fontSize"], size);
        assert_eq!(config.editor.font_size, 12.5);
        assert_eq!(config.editor.line_height, 1.25);
        // Old strict readers see exactly their original file, not a new key.
        assert_eq!(fs_err::read(&path).unwrap(), original);
    }
    let chat = fs_err::read(&sidecar).unwrap();
    let config = patch_file(&path, json!({"editor": {"fontSize": 18}})).unwrap();
    assert_eq!(config.editor.font_size, 18.0);
    assert_eq!(config.chat.font_size, 32.0);
    assert_eq!(fs_err::read(&sidecar).unwrap(), chat);
    let old_file = toml::from_str::<Config>(&fs_err::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(old_file.editor.font_size, 18.0);
    assert_eq!(old_file.chat.font_size, 14.0);
    assert_eq!(
        patch_file(&path, json!({"chat": {"fontSize": null}}))
            .unwrap()
            .chat
            .font_size,
        14.0
    );
}

#[test]
fn chat_typography_rejects_invalid_values_without_replacing_the_saved_setting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested/config.toml");
    patch_file(&path, json!({"chat": {"fontSize": 16}})).unwrap();
    for patch in [
        json!({"fontSize": 7}),
        json!({"fontSize": 33}),
        json!({"fontSize": "large"}),
        json!({"unknown": 16}),
    ] {
        assert!(patch_file(&path, json!({"chat": patch})).is_err());
        assert_eq!(load(&path).unwrap().chat.font_size, 16.0);
    }
    for text in [
        "fontSize = nan",
        "fontSize = inf",
        "fontSize = -inf",
        "fontSize = 7",
        "fontSize = 33",
        "fontSize = 'large'",
    ] {
        fs_err::write(path.with_file_name("chat.toml"), text).unwrap();
        let error = format!("{:#}", load(&path).unwrap_err());
        assert!(error.contains("chat.toml"), "{error}");
    }
}

#[test]
fn send_after_turn_lives_in_its_own_file_so_config_toml_stays_rollback_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let setting = dir.path().join("send-after-turn.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();
    assert!(!load(&path).unwrap().send_after_turn.enabled);
    let config = patch_file(&path, json!({"sendAfterTurn": {"enabled": true}})).unwrap();
    assert!(config.send_after_turn.enabled);
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "defaultModel = \"gpt-5.5\"\n"
    );
    toml::from_str::<Config>(&fs_err::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        fs_err::read_to_string(&setting).unwrap(),
        "enabled = true\n"
    );
    assert!(load(&path).unwrap().send_after_turn.enabled);

    let error = format!(
        "{:#}",
        patch_file(&path, json!({"sendAfterTurn": {"key": "tab"}})).unwrap_err()
    );
    assert!(error.contains("key"), "{error}");
    fs_err::write(&setting, "enabled = \"yes\"\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("send-after-turn.toml"), "{error}");
}

#[test]
fn shared_daemon_lives_in_its_own_file_so_config_toml_stays_rollback_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let setting = dir.path().join("shared-daemon.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();
    assert!(!load(&path).unwrap().shared_daemon.enabled);
    let config = patch_file(&path, json!({"sharedDaemon": {"enabled": true}})).unwrap();
    assert!(config.shared_daemon.enabled);
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "defaultModel = \"gpt-5.5\"\n"
    );
    toml::from_str::<Config>(&fs_err::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        fs_err::read_to_string(&setting).unwrap(),
        "enabled = true\n"
    );
    assert!(load(&path).unwrap().shared_daemon.enabled);

    let error = format!(
        "{:#}",
        patch_file(&path, json!({"sharedDaemon": {"unknown": true}})).unwrap_err()
    );
    assert!(error.contains("unknown"), "{error}");
    fs_err::write(&setting, "enabled = \"yes\"\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("shared-daemon.toml"), "{error}");
}

#[test]
fn the_next_message_model_lives_in_its_own_file_and_is_off_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let setting = dir.path().join("next-message.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();
    // Off by default: no file, and an empty model.
    assert_eq!(load(&path).unwrap().next_message.model, "");
    assert!(!setting.exists());
    let config = patch_file(
        &path,
        json!({"nextMessage": {"model": "openai/gpt-5.4-mini"}}),
    )
    .unwrap();
    assert_eq!(config.next_message.model, "openai/gpt-5.4-mini");
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "defaultModel = \"gpt-5.5\"\n"
    );
    toml::from_str::<Config>(&fs_err::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        fs_err::read_to_string(&setting).unwrap(),
        "model = \"openai/gpt-5.4-mini\"\n"
    );
    assert_eq!(
        load(&path).unwrap().next_message.model,
        "openai/gpt-5.4-mini"
    );

    let error = format!(
        "{:#}",
        patch_file(&path, json!({"nextMessage": {"unknown": true}})).unwrap_err()
    );
    assert!(error.contains("unknown"), "{error}");
    fs_err::write(&setting, "model = 3\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("next-message.toml"), "{error}");
}

#[test]
fn reviewer_effort_lives_in_its_own_file_so_config_toml_stays_rollback_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let setting = dir.path().join("review-effort.toml");
    fs_err::write(&path, "[review]\nmodel = \"fable\"\n").unwrap();
    let config = load(&path).unwrap();
    assert_eq!(config.review.model, "fable");
    // No file: the reviewer runs at the effort of the thread that spawns it.
    assert_eq!(config.review_effort.effort, "");

    let config = patch_file(&path, json!({"reviewEffort": {"effort": "xhigh"}})).unwrap();
    assert_eq!(json!(config)["reviewEffort"]["effort"], "xhigh");
    assert_eq!(load(&path).unwrap().review_effort.effort, "xhigh");
    // A build that rejects unknown `[review]` keys still reads `config.toml`.
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "[review]\nmodel = \"fable\"\n"
    );
    assert_eq!(
        fs_err::read_to_string(&setting).unwrap(),
        "effort = \"xhigh\"\n"
    );

    let config = patch_file(&path, json!({"reviewEffort": {"effort": "medium"}})).unwrap();
    assert_eq!(config.review_effort.effort, "medium");
    assert!(patch_file(&path, json!({"reviewEffort": {"model": "astra"}})).is_err());
    fs_err::write(&setting, "effort = 3\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("review-effort.toml"), "{error}");
}

#[test]
fn the_title_bar_names_the_warp_until_its_own_file_says_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let setting = dir.path().join("title-bar.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();
    // No file yet: the warp is named.
    let config = load(&path).unwrap();
    assert!(config.title_bar.warp_name);
    assert_eq!(json!(config)["titleBar"]["warpName"], true);

    let config = patch_file(&path, json!({"titleBar": {"warpName": false}})).unwrap();
    assert!(!config.title_bar.warp_name);
    assert_eq!(json!(config)["titleBar"]["warpName"], false);
    assert!(!load(&path).unwrap().title_bar.warp_name);
    // Builds that reject unknown keys in `config.toml` still read it
    // unchanged after a rollback.
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "defaultModel = \"gpt-5.5\"\n"
    );
    assert_eq!(
        fs_err::read_to_string(&setting).unwrap(),
        "warpName = false\n"
    );
    let config = patch_file(&path, json!({"titleBar": {"warpName": true}})).unwrap();
    assert!(config.title_bar.warp_name);

    for patch in [json!({"warpName": "no"}), json!({"mirror": true})] {
        assert!(patch_file(&path, json!({"titleBar": patch})).is_err());
        assert!(load(&path).unwrap().title_bar.warp_name);
    }
    // A file that sets nothing keeps the default, not `false`.
    fs_err::write(&setting, "").unwrap();
    assert!(load(&path).unwrap().title_bar.warp_name);
    fs_err::write(&setting, "warpName = 1\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("title-bar.toml"), "{error}");
}

#[test]
fn sidebar_folds_idle_threads_until_its_own_file_says_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let setting = dir.path().join("sidebar.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();
    // No file yet: idle threads fold by default.
    let config = load(&path).unwrap();
    assert!(config.sidebar.fold_idle);
    assert_eq!(json!(config)["sidebar"]["foldIdle"], true);

    let config = patch_file(&path, json!({"sidebar": {"foldIdle": false}})).unwrap();
    assert!(!config.sidebar.fold_idle);
    assert_eq!(json!(config)["sidebar"]["foldIdle"], false);
    // Read back from disk, as a restart or a reload does.
    assert!(!load(&path).unwrap().sidebar.fold_idle);
    // Builds that reject unknown keys in `config.toml` still read it
    // unchanged after a rollback.
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "defaultModel = \"gpt-5.5\"\n"
    );
    assert_eq!(
        fs_err::read_to_string(&setting).unwrap(),
        "foldIdle = false\n"
    );

    let config = patch_file(&path, json!({"sidebar": {"foldIdle": true}})).unwrap();
    assert!(config.sidebar.fold_idle);
    assert!(load(&path).unwrap().sidebar.fold_idle);

    for patch in [json!({"foldIdle": "no"}), json!({"mirror": true})] {
        assert!(patch_file(&path, json!({"sidebar": patch})).is_err());
        assert!(load(&path).unwrap().sidebar.fold_idle);
    }

    // Patching both `config.toml` and `sidebar.toml` together persists both.
    let config = patch_file(
        &path,
        json!({"defaultModel": "claude-opus-5-5", "sidebar": {"foldIdle": false}}),
    )
    .unwrap();
    assert_eq!(config.default_model, "claude-opus-5-5");
    assert!(!config.sidebar.fold_idle);
    let reloaded = load(&path).unwrap();
    assert_eq!(reloaded.default_model, "claude-opus-5-5");
    assert!(!reloaded.sidebar.fold_idle);
    assert!(
        !fs_err::read_to_string(&path).unwrap().contains("foldIdle"),
        "config.toml must stay free of sidebar keys for rollback safety"
    );

    // A file that sets nothing keeps the default, not `false`.
    fs_err::write(&setting, "").unwrap();
    assert!(load(&path).unwrap().sidebar.fold_idle);
    fs_err::write(&setting, "foldIdle = 1\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("sidebar.toml"), "{error}");
}

#[test]
fn the_needs_you_tab_stays_hidden_until_its_own_file_shows_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let sidebar = dir.path().join("sidebar.toml");
    let setting = dir.path().join("sidebar-tabs.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();
    fs_err::write(&sidebar, "foldIdle = false\n").unwrap();
    // No file yet: no Needs you tab.
    let config = load(&path).unwrap();
    assert!(!config.sidebar_tabs.needs_you);
    assert_eq!(json!(config)["sidebarTabs"]["needsYou"], false);

    let config = patch_file(&path, json!({"sidebarTabs": {"needsYou": true}})).unwrap();
    assert!(config.sidebar_tabs.needs_you);
    assert_eq!(json!(config)["sidebarTabs"]["needsYou"], true);
    // Read back from disk, as a restart or a reload does.
    assert!(load(&path).unwrap().sidebar_tabs.needs_you);
    // Builds that reject unknown keys in `config.toml` or `sidebar.toml`
    // still read both unchanged after a rollback.
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "defaultModel = \"gpt-5.5\"\n"
    );
    assert_eq!(
        fs_err::read_to_string(&sidebar).unwrap(),
        "foldIdle = false\n"
    );
    assert_eq!(
        fs_err::read_to_string(&setting).unwrap(),
        "needsYou = true\n"
    );

    for patch in [json!({"needsYou": "yes"}), json!({"foldIdle": true})] {
        assert!(patch_file(&path, json!({"sidebarTabs": patch})).is_err());
        assert!(load(&path).unwrap().sidebar_tabs.needs_you);
    }
    let config = patch_file(&path, json!({"sidebarTabs": {"needsYou": false}})).unwrap();
    assert!(!config.sidebar_tabs.needs_you);
    assert!(!config.sidebar.fold_idle);

    // A file that sets nothing keeps the default.
    fs_err::write(&setting, "").unwrap();
    assert!(!load(&path).unwrap().sidebar_tabs.needs_you);
    fs_err::write(&setting, "needsYou = 1\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("sidebar-tabs.toml"), "{error}");
}

#[test]
fn web_links_open_in_a_browser_tab_until_their_own_file_says_the_default_browser() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let setting = dir.path().join("web-links.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();
    // No file yet: off, as before the setting.
    let config = load(&path).unwrap();
    assert!(!config.web_links.default_browser);
    assert_eq!(json!(config)["webLinks"]["defaultBrowser"], false);

    let config = patch_file(&path, json!({"webLinks": {"defaultBrowser": true}})).unwrap();
    assert!(config.web_links.default_browser);
    assert_eq!(json!(config)["webLinks"]["defaultBrowser"], true);
    // Read back from disk, as a restart or a reload does.
    assert!(load(&path).unwrap().web_links.default_browser);
    // Builds that reject unknown keys in `config.toml` still read it
    // unchanged after a rollback.
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "defaultModel = \"gpt-5.5\"\n"
    );
    assert_eq!(
        fs_err::read_to_string(&setting).unwrap(),
        "defaultBrowser = true\n"
    );

    for patch in [
        json!({"defaultBrowser": "yes"}),
        json!({"url": "https://example.com"}),
    ] {
        assert!(patch_file(&path, json!({"webLinks": patch})).is_err());
        assert!(load(&path).unwrap().web_links.default_browser);
    }
    let config = patch_file(&path, json!({"webLinks": {"defaultBrowser": false}})).unwrap();
    assert!(!config.web_links.default_browser);
    assert!(!load(&path).unwrap().web_links.default_browser);
    // A file that sets nothing keeps the default.
    fs_err::write(&setting, "").unwrap();
    assert!(!load(&path).unwrap().web_links.default_browser);
    fs_err::write(&setting, "defaultBrowser = 1\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("web-links.toml"), "{error}");
}

#[test]
fn pr_links_open_in_the_prs_tab_until_their_own_file_says_the_default_browser() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let setting = dir.path().join("pr-links.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();
    let config = load(&path).unwrap();
    assert!(!config.pr_links.default_browser);
    assert_eq!(json!(config)["prLinks"]["defaultBrowser"], false);

    let config = patch_file(&path, json!({"prLinks": {"defaultBrowser": true}})).unwrap();
    assert!(config.pr_links.default_browser);
    assert!(!config.web_links.default_browser);
    assert_eq!(json!(config)["prLinks"]["defaultBrowser"], true);
    assert!(load(&path).unwrap().pr_links.default_browser);
    // Builds without the setting never read `pr-links.toml`, and still read
    // `config.toml` and `web-links.toml` unchanged after a rollback.
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "defaultModel = \"gpt-5.5\"\n"
    );
    assert!(!dir.path().join("web-links.toml").exists());
    assert_eq!(
        fs_err::read_to_string(&setting).unwrap(),
        "defaultBrowser = true\n"
    );

    assert!(patch_file(&path, json!({"prLinks": {"defaultBrowser": "yes"}})).is_err());
    assert!(load(&path).unwrap().pr_links.default_browser);
    let config = patch_file(&path, json!({"prLinks": {"defaultBrowser": false}})).unwrap();
    assert!(!config.pr_links.default_browser);
    fs_err::write(&setting, "defaultBrowser = 1\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("pr-links.toml"), "{error}");
}

#[test]
fn rich_html_briefs_default_off_and_live_in_their_own_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let setting = dir.path().join("briefs.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();
    // No file yet: off by default, backwards-compatible with existing configs.
    let config = load(&path).unwrap();
    assert!(!config.briefs.rich_html);
    assert_eq!(json!(config)["briefs"]["richHtml"], false);

    let config = patch_file(&path, json!({"briefs": {"richHtml": true}})).unwrap();
    assert!(config.briefs.rich_html);
    assert_eq!(json!(config)["briefs"]["richHtml"], true);
    // Persists to briefs.toml and reloads cleanly.
    assert!(load(&path).unwrap().briefs.rich_html);
    // Builds that reject unknown keys in `config.toml` still read it unchanged after a rollback.
    let main_config = fs_err::read_to_string(&path).unwrap();
    assert!(!main_config.contains("briefs"), "{main_config}");
    assert!(!main_config.contains("richHtml"), "{main_config}");

    for bad in [json!({"richHtml": "yes"}), json!({"unknownKey": true})] {
        assert!(patch_file(&path, json!({"briefs": bad})).is_err());
        assert!(load(&path).unwrap().briefs.rich_html);
    }

    let config = patch_file(&path, json!({"briefs": {"richHtml": false}})).unwrap();
    assert!(!config.briefs.rich_html);
    assert!(!load(&path).unwrap().briefs.rich_html);

    // An empty briefs.toml keeps the default (false).
    fs_err::write(&setting, "").unwrap();
    assert!(!load(&path).unwrap().briefs.rich_html);

    fs_err::write(&setting, "richHtml = 1\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("briefs.toml"), "{error}");
}

#[test]
fn compaction_cap_defaults_off_and_lives_in_its_own_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let setting = dir.path().join("compaction.toml");
    let initial = "defaultModel = \"gpt-5.5\"\n";
    fs_err::write(&path, initial).unwrap();

    // Missing compaction.toml leaves the cap off without touching config.toml.
    let config = load(&path).unwrap();
    assert_eq!(config.compaction.persistent_compaction_max_tokens, None);
    assert_eq!(config.compaction.persistent_max_tokens(), None);

    // Empty compaction.toml keeps the cap off.
    fs_err::write(&setting, "").unwrap();
    assert_eq!(
        load(&path).unwrap().compaction.persistent_max_tokens(),
        None
    );

    // Explicit positive override works while config.toml stays rollback-readable,
    // and unrelated config patches preserve the loaded compaction override.
    fs_err::write(&setting, "persistentCompactionMaxTokens = 250000\n").unwrap();
    assert_eq!(
        load(&path).unwrap().compaction.persistent_max_tokens(),
        Some(250_000)
    );
    assert_eq!(fs_err::read_to_string(&path).unwrap(), initial);
    let patched = patch_file(&path, json!({"defaultModel": "gpt-5.6"})).unwrap();
    assert_eq!(patched.compaction.persistent_max_tokens(), Some(250_000));
    let main_config = fs_err::read_to_string(&path).unwrap();
    assert!(!main_config.contains("compaction"), "{main_config}");
    assert!(
        !main_config.contains("persistentCompactionMaxTokens"),
        "{main_config}"
    );

    // Zero disables the cap in TOML; null disables it in JSON.
    fs_err::write(&setting, "persistentCompactionMaxTokens = 0\n").unwrap();
    let disabled = load(&path).unwrap();
    assert_eq!(
        disabled.compaction.persistent_compaction_max_tokens,
        Some(0)
    );
    assert_eq!(disabled.compaction.persistent_max_tokens(), None);

    let from_null: crate::config::Compaction =
        serde_json::from_value(json!({"persistentCompactionMaxTokens": null})).unwrap();
    assert_eq!(from_null.persistent_compaction_max_tokens, None);
    assert_eq!(from_null.persistent_max_tokens(), None);

    let from_empty_json: crate::config::Compaction = serde_json::from_value(json!({})).unwrap();
    assert_eq!(from_empty_json.persistent_max_tokens(), None);

    // Unknown keys are rejected.
    fs_err::write(&setting, "unknownKey = 123\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("compaction.toml"), "{error}");
}

#[test]
fn ticks_toml_sets_the_backoff_cap_and_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let setting = dir.path().join("ticks.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();

    assert_eq!(load(&path).unwrap().ticks, crate::config::Ticks::default());

    fs_err::write(
        &setting,
        "tickBackoffMaxMinutes = 0\ntickPrompt = \"Check CI.\"\n",
    )
    .unwrap();
    let ticks = load(&path).unwrap().ticks;
    assert_eq!(ticks.tick_backoff_max_minutes, 0);
    assert_eq!(ticks.tick_prompt, "Check CI.");

    fs_err::write(&setting, "tickPrompt = \"Check CI.\"\n").unwrap();
    assert_eq!(load(&path).unwrap().ticks.tick_backoff_max_minutes, 480);

    fs_err::write(&setting, "maxQuietTickMinutes = 60\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("ticks.toml"), "{error}");
}

#[test]
fn the_status_bar_reads_and_patches_its_own_side_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let setting = dir.path().join("status-bar.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();

    let config = load(&path).unwrap();
    assert_eq!(config.status_bar, StatusBar::default());
    assert_eq!(json!(config)["statusBar"], json!({}));

    let config = patch_file(&path, json!({"statusBar": {"hide": ["head", "build"]}})).unwrap();
    assert_eq!(config.status_bar.left, None);
    assert_eq!(config.status_bar.right, None);
    assert_eq!(config.status_bar.hide, ["head", "build"]);
    assert_eq!(
        json!(config)["statusBar"],
        json!({"hide": ["head", "build"]})
    );
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "defaultModel = \"gpt-5.5\"\n"
    );
    assert_eq!(
        fs_err::read_to_string(&setting).unwrap(),
        "hide = [\n    \"head\",\n    \"build\",\n]\n"
    );

    let config = patch_file(
        &path,
        json!({"statusBar": {"left": ["branch", "workspace"], "right": ["host"]}}),
    )
    .unwrap();
    assert_eq!(
        config.status_bar.left,
        Some(vec!["branch".to_owned(), "workspace".to_owned()])
    );
    assert_eq!(config.status_bar.right, Some(vec!["host".to_owned()]));
    assert_eq!(config.status_bar.hide, ["head", "build"]);

    let config = patch_file(&path, json!({"statusBar": {"left": null, "hide": []}})).unwrap();
    assert_eq!(config.status_bar.left, None);
    assert_eq!(config.status_bar.right, Some(vec!["host".to_owned()]));
    assert!(config.status_bar.hide.is_empty());

    for bad in [json!({"hide": "head"}), json!({"center": ["host"]})] {
        assert!(patch_file(&path, json!({"statusBar": bad})).is_err());
    }

    fs_err::write(&setting, "").unwrap();
    assert_eq!(load(&path).unwrap().status_bar, StatusBar::default());

    fs_err::write(&setting, "hide = \"head\"\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("status-bar.toml"), "{error}");
}

#[test]
fn full_width_chat_tables_live_apart_from_chat_typography() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let typography = dir.path().join("chat.toml");
    let setting = dir.path().join("chat-tables.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();
    fs_err::write(&typography, "fontSize = 16.0\n").unwrap();
    assert!(load(&path).unwrap().chat_tables.full_width);

    let config = patch_file(&path, json!({"chatTables": {"fullWidth": false}})).unwrap();
    assert!(!config.chat_tables.full_width);
    assert_eq!(json!(config)["chatTables"]["fullWidth"], false);
    assert!(!load(&path).unwrap().chat_tables.full_width);
    // Builds that reject unknown keys in `config.toml` and `chat.toml` still
    // read both unchanged after a rollback.
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "defaultModel = \"gpt-5.5\"\n"
    );
    assert_eq!(
        fs_err::read_to_string(&typography).unwrap(),
        "fontSize = 16.0\n"
    );
    assert_eq!(config.chat.font_size, 16.0);
    assert_eq!(
        fs_err::read_to_string(&setting).unwrap(),
        "fullWidth = false\n"
    );

    for patch in [json!({"fullWidth": "yes"}), json!({"fontSize": 18})] {
        assert!(patch_file(&path, json!({"chatTables": patch})).is_err());
        assert!(!load(&path).unwrap().chat_tables.full_width);
    }
    fs_err::write(&setting, "fullWidth = 1\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("chat-tables.toml"), "{error}");
}

#[test]
fn retired_connectors_and_executive_assistant_config_load_cleanly_and_ignore_legacy_files() {
    use std::sync::{Arc, Mutex};
    struct Warnings(Arc<Mutex<Vec<String>>>);
    impl tracing::Subscriber for Warnings {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Text(String);
            impl tracing::field::Visit for Text {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}");
                    }
                }
            }
            let mut text = Text(String::new());
            event.record(&mut text);
            self.0.lock().unwrap().push(text.0);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let connectors_file = dir.path().join("connectors.toml");
    let ea_file = dir.path().join("executive-assistant.toml");

    // Legacy side files from an earlier build (even with broken TOML) are ignored
    // and never rewritten, so rollback finds them intact.
    let legacy_connectors =
        "assistantWasOn = true\n[permissions.notion]\npermission = \"read_write\"\n";
    let legacy_ea = "enabled = \"invalid-legacy-value\"\n";
    fs_err::write(&connectors_file, legacy_connectors).unwrap();
    fs_err::write(&ea_file, legacy_ea).unwrap();

    // Old or migrated config.toml containing legacy [connectors], [executiveAssistant],
    // [executive_assistant], and [assistant] tables still loads cleanly.
    fs_err::write(
        &path,
        concat!(
            "defaultModel = \"gpt-5.5\"\n",
            "pigeonPost = true\n",
            "\n[connectors]\nassistantWasOn = true\n",
            "\n[connectors.permissions.google]\npermission = \"read\"\n",
            "\n[executiveAssistant]\nenabled = true\n",
            "\n[executive_assistant]\nenabled = true\n",
            "\n[assistant]\nenabled = true\n",
        ),
    )
    .unwrap();

    let warnings = Arc::new(Mutex::new(Vec::new()));
    let config =
        tracing::subscriber::with_default(Warnings(warnings.clone()), || load(&path)).unwrap();
    assert_eq!(config.default_model, "gpt-5.5");
    assert!(config.pigeon_post);

    // Serialized config omits both retired sections so older desktop windows hide them.
    let serialized = json!(config);
    assert!(serialized.get("connectors").is_none(), "{serialized}");
    assert!(
        serialized.get("executiveAssistant").is_none(),
        "{serialized}"
    );

    let warnings = warnings.lock().unwrap().clone();
    for key in [
        "[connectors]",
        "[executiveAssistant]",
        "[executive_assistant]",
        "[assistant]",
    ] {
        assert!(
            warnings.iter().any(|warning| warning.contains(key)),
            "expected warning for {key}, got {warnings:?}"
        );
    }

    // Next save drops the retired tables from config.toml while keeping other settings
    // and leaving legacy side files untouched.
    patch_file(&path, json!({"keepAwake": false})).unwrap();
    let saved = fs_err::read_to_string(&path).unwrap();
    for removed in [
        "connectors",
        "executiveAssistant",
        "executive_assistant",
        "assistant",
    ] {
        assert!(!saved.contains(removed), "{saved}");
    }
    assert!(saved.contains("defaultModel = \"gpt-5.5\""), "{saved}");
    assert!(saved.contains("pigeonPost = true"), "{saved}");
    toml::from_str::<Config>(&saved).unwrap();
    assert_eq!(
        fs_err::read_to_string(&connectors_file).unwrap(),
        legacy_connectors
    );
    assert_eq!(fs_err::read_to_string(&ea_file).unwrap(), legacy_ea);

    // An older client sending retired connector / executiveAssistant patches is not refused
    // and does not reintroduce those keys or modify the legacy side files.
    patch_file(
        &path,
        json!({
            "connectors": {"notion": {"permission": "read_write"}},
            "executiveAssistant": {"enabled": true},
            "pigeonPost": false,
        }),
    )
    .unwrap();
    let after = fs_err::read_to_string(&path).unwrap();
    assert!(!after.contains("connectors"), "{after}");
    assert!(!after.contains("executiveAssistant"), "{after}");
    assert!(!load(&path).unwrap().pigeon_post);
    assert_eq!(
        fs_err::read_to_string(&connectors_file).unwrap(),
        legacy_connectors
    );
    assert_eq!(fs_err::read_to_string(&ea_file).unwrap(), legacy_ea);
}

#[test]
fn memory_opt_in_lives_in_its_own_file_so_config_toml_stays_rollback_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let setting = dir.path().join("memory.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();
    let memory = load(&path).unwrap().memory;
    assert!(!memory.enabled && memory.defaults.consume && memory.defaults.capture);
    assert!(!memory.inference.enabled);
    let config = patch_file(
        &path,
        json!({"memory": {"enabled": true, "defaults": {"capture": false}}}),
    )
    .unwrap();
    assert!(config.memory.enabled && !config.memory.defaults.capture);
    assert!(config.memory.defaults.consume);
    assert!(json!(config)["memory"]["enabled"].as_bool().unwrap());
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "defaultModel = \"gpt-5.5\"\n"
    );
    toml::from_str::<Config>(&fs_err::read_to_string(&path).unwrap()).unwrap();
    let saved: toml::Value = toml::from_str(&fs_err::read_to_string(&setting).unwrap()).unwrap();
    assert_eq!(saved["enabled"], toml::Value::Boolean(true));
    assert_eq!(saved["defaults"]["capture"], toml::Value::Boolean(false));
    assert!(load(&path).unwrap().memory.enabled);
    let error = format!(
        "{:#}",
        patch_file(&path, json!({"memory": {"dreaming": true}})).unwrap_err()
    );
    assert!(error.contains("dreaming"), "{error}");
    fs_err::write(&setting, "enabled = \"yes\"\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("memory.toml"), "{error}");
}

#[test]
fn what_the_memory_agent_may_do_alone_is_its_own_file_and_no_older_setting_grants_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let memory = dir.path().join("memory.toml");
    let setting = dir.path().join("memory-agent.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();
    // A memory.toml as an earlier build wrote it, inference on: that
    // grants the memory agent nothing.
    fs_err::write(&memory, "enabled = true\n\n[inference]\nenabled = true\n").unwrap();
    let config = load(&path).unwrap();
    assert!(config.memory.inference.enabled);
    assert!(!config.memory_agent.autonomous);
    let before = fs_err::read_to_string(&memory).unwrap();
    let config = patch_file(&path, json!({"memoryAgent": {"autonomous": true}})).unwrap();
    assert!(config.memory_agent.autonomous);
    assert!(
        json!(config)["memoryAgent"]["autonomous"]
            .as_bool()
            .unwrap()
    );
    // Its own file: config.toml and memory.toml are as they were, so a
    // build from before the setting reads both.
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "defaultModel = \"gpt-5.5\"\n"
    );
    assert_eq!(fs_err::read_to_string(&memory).unwrap(), before);
    let saved: toml::Value = toml::from_str(&fs_err::read_to_string(&setting).unwrap()).unwrap();
    assert_eq!(saved["autonomous"], toml::Value::Boolean(true));
    assert!(load(&path).unwrap().memory_agent.autonomous);
    let error = format!(
        "{:#}",
        patch_file(&path, json!({"memoryAgent": {"purge": true}})).unwrap_err()
    );
    assert!(error.contains("purge"), "{error}");
}

#[test]
fn web_search_limits_live_in_their_own_file_so_config_toml_stays_rollback_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let setting = dir.path().join("web-search.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();
    let defaults = load(&path).unwrap().web_search;
    assert_eq!(
        (defaults.daily_limit, defaults.thread_daily_limit),
        (10_000, 50)
    );
    assert_eq!(defaults.base_url, "https://google.serper.dev");
    let config = patch_file(&path, json!({"webSearch": {"dailyLimit": 20}})).unwrap();
    assert_eq!(config.web_search.daily_limit, 20);
    assert_eq!(config.web_search.thread_daily_limit, 50);
    assert_eq!(json!(config)["webSearch"]["dailyLimit"], 20);
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "defaultModel = \"gpt-5.5\"\n"
    );
    toml::from_str::<Config>(&fs_err::read_to_string(&path).unwrap()).unwrap();
    assert!(
        fs_err::read_to_string(&setting)
            .unwrap()
            .contains("dailyLimit = 20")
    );
    assert_eq!(load(&path).unwrap().web_search.daily_limit, 20);
    for patch in [
        json!({"dailyLimit": -1}),
        json!({"dailyLimit": 1.5}),
        json!({"key": "x"}),
    ] {
        assert!(patch_file(&path, json!({"webSearch": patch})).is_err());
        assert_eq!(load(&path).unwrap().web_search.daily_limit, 20);
    }
    fs_err::write(&setting, "dailyLimit = \"many\"\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("web-search.toml"), "{error}");
}

#[test]
fn a_released_clients_enter_key_setting_round_trips_in_composer_toml() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let composer = dir.path().join("composer.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();
    assert_eq!(
        json!(load(&path).unwrap())["composer"],
        json!({"enterAction": "steer"})
    );
    fs_err::write(&composer, "enterAction = \"queue\"\n").unwrap();
    assert_eq!(
        json!(load(&path).unwrap())["composer"],
        json!({"enterAction": "queue"}),
        "a released client still reads its saved Queue preference"
    );
    let config = patch_file(
        &path,
        json!({"composer": {"enterAction": "steer"}, "defaultEffort": "low"}),
    )
    .unwrap();
    assert_eq!(config.composer.enter_action, EnterAction::Steer);
    assert_eq!(config.default_effort, "low");
    assert_eq!(
        fs_err::read_to_string(&composer).unwrap(),
        "enterAction = \"steer\"\n"
    );
    assert!(!fs_err::read_to_string(&path).unwrap().contains("composer"));
    toml::from_str::<Config>(&fs_err::read_to_string(&path).unwrap()).unwrap();
    let error = format!(
        "{:#}",
        patch_file(&path, json!({"composer": {"enterAction": "send"}})).unwrap_err()
    );
    assert!(
        error.contains("enterAction") && !error.contains("\"send\""),
        "{error}"
    );
}

#[test]
fn worktree_timeout_defaults_validates_and_keeps_legacy_config_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let sidecar = dir.path().join("worktree.toml");
    let defaults = load(&path).unwrap().worktree_timeout;
    assert_eq!(defaults.command_limit(), Duration::from_secs(600));
    assert_eq!(defaults.setup_wait(), Duration::from_secs(1800));
    assert!(!sidecar.exists());

    fs_err::write(&path, "defaultEffort = 'low'\n").unwrap();
    let original = fs_err::read(&path).unwrap();
    for seconds in [1, 600, 1200, 86_400] {
        fs_err::write(&sidecar, format!("timeoutSecs = {seconds}\n")).unwrap();
        let config = load(&path).unwrap();
        let timeout = config.worktree_timeout;
        assert_eq!(timeout.command_limit(), Duration::from_secs(seconds));
        assert_eq!(timeout.setup_wait(), Duration::from_secs(2 * seconds + 600));
        assert!(Instant::now().checked_add(timeout.setup_wait()).is_some());
        assert_eq!(fs_err::read(&path).unwrap(), original);
        // The config shape older strict readers see never gains this key.
        let serialized = serde_json::to_value(&config).unwrap();
        assert!(serialized.get("worktreeTimeout").is_none());
        assert_eq!(
            serialized,
            serde_json::to_value(
                toml::from_str::<Config>(&fs_err::read_to_string(&path).unwrap(),).unwrap()
            )
            .unwrap()
        );
    }
    let before = fs_err::read(&sidecar).unwrap();
    let patched = patch_file(&path, json!({"editor": {"fontSize": 14}})).unwrap();
    assert_eq!(
        patched.worktree_timeout.command_limit(),
        Duration::from_secs(86_400)
    );
    assert_eq!(fs_err::read(&sidecar).unwrap(), before);
    toml::from_str::<Config>(&fs_err::read_to_string(&path).unwrap()).unwrap();
    assert!(patch_file(&path, json!({"worktreeTimeout": {"timeoutSecs": 600}})).is_err());
}

#[test]
fn worktree_timeout_rejects_invalid_sidecars_instead_of_silently_defaulting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let sidecar = dir.path().join("worktree.toml");
    for text in [
        "timeoutSecs = 0",
        "timeoutSecs = 86401",
        "timeoutSecs = -1",
        "timeoutSecs = 1.5",
        "timeoutSecs = '600'",
        "timeoutSecs = 9223372036854775807",
        "timeoutSeconds = 600",
        "[",
    ] {
        fs_err::write(&sidecar, text).unwrap();
        let error = load(&path).unwrap_err();
        assert!(
            format!("{error:#}").contains("worktree.toml"),
            "{text}: {error:#}"
        );
    }
    fs_err::remove_file(&sidecar).unwrap();
    fs_err::create_dir(&sidecar).unwrap();
    assert!(
        load(&path).is_err(),
        "unreadable sidecars must not silently default"
    );
}

#[test]
fn update_channel_persists_and_rejects_unknown_channels() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    assert_eq!(load(&path).unwrap().update_channel, None);
    for channel in [
        river_pilot_installer::Channel::Main,
        river_pilot_installer::Channel::Release,
    ] {
        patch_file(&path, json!({"updateChannel": channel})).unwrap();
        assert_eq!(load(&path).unwrap().update_channel, Some(channel));
    }
    let before = fs_err::read(&path).unwrap();
    assert!(patch_file(&path, json!({"updateChannel": "unknown"})).is_err());
    assert_eq!(fs_err::read(&path).unwrap(), before);
}

#[test]
fn a_null_patch_value_removes_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let sign_in = |issuer: &str| json!({"issuer": issuer, "clientId": "river-pilot"});
    patch_file(
        &path,
        json!({"signIns": {
            "work": sign_in("https://work.example.com"),
            "home": sign_in("https://home.example.com"),
        }}),
    )
    .unwrap();
    let config = patch_file(&path, json!({"signIns": {"work": null}})).unwrap();
    assert_eq!(config.sign_ins.keys().collect::<Vec<_>>(), ["home"]);
    assert_eq!(
        load(&path).unwrap().sign_ins.keys().collect::<Vec<_>>(),
        ["home"]
    );
    patch_file(&path, json!({"editor": {"fontSize": 14.0}})).unwrap();
    let config = patch_file(&path, json!({"editor": {"fontSize": null}})).unwrap();
    assert_eq!(config.editor.font_size, Editor::default().font_size);
}

#[test]
fn worktree_location_is_validated_and_persisted_without_moving_folders() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    assert_eq!(
        load(&path).unwrap().worktrees.location,
        WorktreeLocation::Adjacent
    );
    fs_err::write(&path, "[worktrees]\nbranchPrefix = 'fix/'\n").unwrap();
    let config = load(&path).unwrap();
    assert_eq!(config.worktrees.location, WorktreeLocation::Adjacent);
    assert_eq!(config.worktrees.branch_prefix, "fix/");
    let parent = dir.path().join("new parent");
    patch_file(
        &path,
        json!({"worktrees":{"location":"custom","directory":parent}}),
    )
    .unwrap();
    let config = load(&path).unwrap();
    assert_eq!(config.worktrees.location, WorktreeLocation::Custom);
    assert_eq!(config.worktrees.directory, parent.to_string_lossy());
    assert!(!parent.exists());
    let before = fs_err::read(&path).unwrap();
    for directory in [
        "".to_owned(),
        "relative/path".to_owned(),
        path.to_string_lossy().into_owned(),
    ] {
        assert!(patch_file(&path, json!({"worktrees":{"directory":directory}})).is_err());
        assert_eq!(fs_err::read(&path).unwrap(), before);
    }
    patch_file(&path, json!({"worktrees":{"location":"managed"}})).unwrap();
    assert_eq!(
        load(&path).unwrap().worktrees.location,
        WorktreeLocation::Managed
    );
    patch_file(&path, json!({"worktrees":{"location":"adjacent"}})).unwrap();
    assert_eq!(
        load(&path).unwrap().worktrees.location,
        WorktreeLocation::Adjacent
    );
    fs_err::write(
        &path,
        "[worktrees]\nlocation = 'custom'\ndirectory = 'relative'\n",
    )
    .unwrap();
    assert!(load(&path).is_err());
}

#[test]
fn managed_worktrees_honor_xdg_data_home() {
    if config_subprocess(
        "managed_worktrees_honor_xdg_data_home",
        &[("XDG_DATA_HOME", OsStr::new("/tmp/river-pilot-xdg-data"))],
    ) {
        return;
    }
    assert_eq!(
        managed_worktree_directory().unwrap(),
        std::path::Path::new("/tmp/river-pilot-xdg-data/river-pilot/worktrees")
    );
}

#[test]
fn managed_worktrees_default_to_home_local_share() {
    if config_subprocess(
        "managed_worktrees_default_to_home_local_share",
        &[
            ("XDG_DATA_HOME", OsStr::new("")),
            ("HOME", OsStr::new("/tmp/river-pilot-home")),
        ],
    ) {
        return;
    }
    assert_eq!(
        managed_worktree_directory().unwrap(),
        std::path::Path::new("/tmp/river-pilot-home/.local/share/river-pilot/worktrees")
    );
}

#[test]
fn managed_worktrees_stay_inside_river_pilot_home_when_set() {
    if config_subprocess(
        "managed_worktrees_stay_inside_river_pilot_home_when_set",
        &[
            ("RIVER_PILOT_HOME", OsStr::new("/tmp/river-pilot-isolated")),
            ("XDG_DATA_HOME", OsStr::new("/tmp/river-pilot-xdg-data")),
            ("HOME", OsStr::new("/tmp/river-pilot-home")),
        ],
    ) {
        return;
    }
    assert_eq!(
        managed_worktree_directory().unwrap(),
        std::path::Path::new("/tmp/river-pilot-isolated/data/worktrees")
    );
}

#[test]
fn default_workspace_is_explicit_validated_and_persisted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    assert!(load(&path).unwrap().default_workspace.is_empty());
    let workspace = dir.path().join("project");
    fs_err::create_dir(&workspace).unwrap();
    let config = patch_file(&path, json!({"defaultWorkspace":workspace})).unwrap();
    let expected = fs_err::canonicalize(&workspace)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(config.default_workspace, expected);
    assert_eq!(load(&path).unwrap().default_workspace, expected);
    let updated = patch_file(&path, json!({"layout":{"mirror":true}})).unwrap();
    assert_eq!(updated.default_workspace, expected);
    assert!(updated.layout.mirror);
    let before = fs_err::read(&path).unwrap();
    for invalid in [
        String::new(),
        "/".into(),
        "relative/path".into(),
        path.to_string_lossy().into_owned(),
        dir.path().join("missing").to_string_lossy().into_owned(),
    ] {
        assert!(patch_file(&path, json!({"defaultWorkspace":invalid})).is_err());
        assert_eq!(fs_err::read(&path).unwrap(), before);
    }
    fs_err::remove_dir(workspace).unwrap();
    assert!(load(&path).is_err());
}

#[test]
fn toml_overrides_merge_over_defaults_and_reject_unknown_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(
        &path,
        "defaultModel = \"claude-fable-5-1\"\n\n[layout]\nmirror = true\n\n[keys]\nnew_thread = \"mod+g\"\n\n[worktrees]\nbranchPrefix = \"ada/\"\n\n[[providers]]\nid = \"gateway\"\napi = \"responses\"\nbaseUrl = \"http://127.0.0.1:4000/v1\"\ncredential = \"none\"\n",
    )
    .unwrap();
    let config = load(&path).unwrap();
    assert!(config.layout.mirror);
    assert_eq!(config.editor.font_size, 11.0);
    assert_eq!(config.editor.line_height, 1.1);
    assert_eq!(config.keys["new_thread"], "mod+g");
    assert_eq!(config.keys["model_palette"], "mod+/");
    assert_eq!(config.default_model, "claude-fable-5-1");
    assert_eq!(config.worktrees.branch_prefix, "ada/");
    assert_eq!(config.window("claude-fable-5-1", 0), 1_000_000);
    assert_eq!(config.window("claude-fable-5-1", 400_000), 400_000);
    assert_eq!(config.providers.len(), 1);
    assert_eq!(config.providers[0].base_url, "http://127.0.0.1:4000/v1");
    assert_eq!(config.providers[0].credential, Credential::None);
    assert_eq!(
        config.providers[0].auth,
        river_pilot_harness::AuthScheme::Bearer
    );
    fs_err::write(&path, "[layout]\nmirrored = true\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("mirrored"), "{error}");
}

#[test]
fn shortcut_edits_land_in_keybindings_toml_not_config_toml() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let config = load(&path).unwrap();
    assert_eq!(config.keys["cycle_effort"], "mod+.");
    assert_eq!(config.keys["cycle_context"], "mod+'");
    patch_file(
        &path,
        json!({"keys": {"cycle_effort": "mod+e", "cycle_context": ""}}),
    )
    .unwrap();
    let file = fs_err::read_to_string(dir.path().join("keybindings.toml")).unwrap();
    assert!(file.contains("cycle_effort = \"mod+e\""), "{file}");
    let config = load(&path).unwrap();
    assert_eq!(config.keybindings.bindings["cycle_effort"], ["cmd+e"]);
    assert!(config.keybindings.bindings["cycle_context"].is_empty());
    assert_eq!(config.keys["cycle_effort"], "mod+e");
    assert!(!config.keys.contains_key("cycle_context"));
    assert_eq!(config.keys["model_palette"], "mod+/");
    patch_file(&path, json!({"keys": {"cycle_effort": null}})).unwrap();
    assert_eq!(load(&path).unwrap().keys["cycle_effort"], "mod+.");
}

#[test]
fn a_rejected_save_leaves_keybindings_toml_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let keybindings = dir.path().join("keybindings.toml");
    patch_file(
        &path,
        json!({"keys": {"new_thread": "mod+g", "send": "mod+enter"}, "defaultWorkspace": dir.path().join("missing")}),
    )
    .unwrap_err();
    assert!(!keybindings.exists());
    fs_err::write(&keybindings, "# mine\nsend = \"mod+enter\"\n").unwrap();
    patch_file(
        &path,
        json!({"keys": {"send": "enter"}, "layout": {"mirror": "sideways"}}),
    )
    .unwrap_err();
    assert_eq!(
        fs_err::read_to_string(&keybindings).unwrap(),
        "# mine\nsend = \"mod+enter\"\n"
    );
    let workspace = dir.path().join("workspace");
    fs_err::create_dir_all(&workspace).unwrap();
    patch_file(&path, json!({"defaultWorkspace": workspace})).unwrap();
    fs_err::remove_dir(&workspace).unwrap();
    patch_file(&path, json!({"keys": {"send": "enter"}})).unwrap_err();
    assert_eq!(
        fs_err::read_to_string(&keybindings).unwrap(),
        "# mine\nsend = \"mod+enter\"\n",
        "a shortcut-only save the config cannot load is undone"
    );
}

#[test]
fn shortcut_edits_mirror_legacy_actions_into_config_keys_for_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(
        &path,
        "defaultModel = \"gpt-5.5\"\n\n[keys]\nnew_thread = \"mod+g\"\nopen_board = \"mod+alt+d\"\n",
    )
    .unwrap();
    let config = load(&path).unwrap();
    assert_eq!(config.keys["new_thread"], "mod+g");
    assert_eq!(config.keys["open_daily"], "mod+alt+d");
    patch_file(
        &path,
        json!({"keys": {"open_plans": "mod+alt+g", "stop": "mod+ ", "send": "mod+enter", "focus_composer": "ctrl+l"}}),
    )
    .unwrap();
    let keybindings = fs_err::read_to_string(dir.path().join("keybindings.toml")).unwrap();
    assert!(
        keybindings.contains("send = \"mod+enter\""),
        "{keybindings}"
    );
    let file: toml::Value = toml::from_str(&fs_err::read_to_string(&path).unwrap()).unwrap();
    let rollback: BTreeMap<String, String> = file["keys"].clone().try_into().unwrap();
    assert_eq!(
        rollback,
        BTreeMap::from([
            ("new_thread".to_owned(), "mod+g".to_owned()),
            ("open_daily".to_owned(), "mod+alt+d".to_owned()),
            ("focus_composer".to_owned(), "ctrl+l".to_owned()),
            ("open_plans".to_owned(), "cmd+alt+g".to_owned()),
            ("stop".to_owned(), "cmd+ ".to_owned()),
        ]),
        "builds before keybindings.toml reject any other action in [keys]"
    );
    let config = load(&path).unwrap();
    assert_eq!(config.keybindings.bindings["stop"], ["cmd+space"]);
    assert_eq!(config.keybindings.bindings["send"], ["cmd+enter"]);
    assert_eq!(config.keybindings.bindings["focus_composer"], ["ctrl+l"]);
    // Clients from before `ctrl` meant Control read it as their `mod`.
    assert_eq!(config.keys["focus_composer"], "mod+l");
    assert!(
        config.keybindings.errors.is_empty(),
        "{:?}",
        config.keybindings.errors
    );
    patch_file(&path, json!({"keys": {"open_plans": null}})).unwrap();
    let config = load(&path).unwrap();
    assert!(config.keybindings.bindings["open_plans"].is_empty());
    assert!(
        !fs_err::read_to_string(&path)
            .unwrap()
            .contains("open_plans")
    );
}

#[test]
fn retired_endpoint_tables_load_without_carrying_over() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs_err::write(
        &path,
        "defaultModel = \"gpt-5.5\"\n\n[openai]\nbaseUrl = \"https://gateway.example/v1\"\nauth = \"tailnet\"\n\n[codex]\nbaseUrl = \"https://relay.example/codex\"\n\n[gemini]\nauth = \"env:KEY\"\n",
    )
    .unwrap();
    let config = load(&path).unwrap();
    assert_eq!(config.default_model, "gpt-5.5");
    assert_eq!(config.providers, crate::provider::defaults());
    // The next save drops them.
    patch_file(&path, json!({"defaultEffort": "low"})).unwrap();
    let file = fs_err::read_to_string(&path).unwrap();
    assert!(
        !file.contains("gateway.example") && !file.contains("[codex]"),
        "{file}"
    );
    assert!(file.contains("defaultEffort"), "{file}");
}

#[test]
fn a_retired_team_table_loads_with_a_warning_and_the_next_save_drops_it() {
    struct Warnings(Arc<std::sync::Mutex<Vec<String>>>);
    struct Message<'a>(&'a mut String);
    impl tracing::field::Visit for Message<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                *self.0 = format!("{value:?}");
            }
        }
    }
    impl tracing::Subscriber for Warnings {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() == tracing::Level::WARN && metadata.target().ends_with("::config")
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut message = String::new();
            event.record(&mut Message(&mut message));
            self.0.lock().unwrap().push(message);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    // As the Settings of a build with Team agents saved it.
    fs_err::write(
        &path,
        "pigeonPost = true\n\n[policy]\nshell = \"ask\"\n\n[team]\nenabled = false\nrequireApproval = true\n",
    )
    .unwrap();
    let warnings = Arc::new(std::sync::Mutex::new(Vec::new()));
    let config =
        tracing::subscriber::with_default(Warnings(warnings.clone()), || load(&path)).unwrap();
    assert!(config.pigeon_post);
    assert_eq!(config.policy.shell, Auto::Ask);
    let warnings = warnings.lock().unwrap().clone();
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains("[team]") && warning.contains("Team agents")),
        "{warnings:?}"
    );
    // The next save drops it and keeps the rest.
    patch_file(&path, json!({"keepAwake": false})).unwrap();
    let file = fs_err::read_to_string(&path).unwrap();
    assert!(
        !file.contains("team") && !file.contains("requireApproval"),
        "{file}"
    );
    assert!(
        file.contains("pigeonPost = true") && file.contains("shell = \"ask\""),
        "{file}"
    );
    // A window from such a build that still sends it is not refused.
    patch_file(
        &path,
        json!({"team": {"enabled": true}, "pigeonPost": false}),
    )
    .unwrap();
    let file = fs_err::read_to_string(&path).unwrap();
    assert!(!file.contains("team"), "{file}");
    assert!(!load(&path).unwrap().pigeon_post);
}

#[test]
fn a_retired_dialect_flag_loads_and_the_next_save_drops_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs_err::write(
        &path,
        "defaultModel = \"svc/m\"\n\n[[providers]]\nid = \"svc\"\napi = \"responses\"\nbaseUrl = \"https://svc.example/v1\"\n\n[providers.dialect]\nserviceErrors = true\nannotations = true\n\n[providers.ownerDialects.other]\nserviceErrors = true\nefforts = [\"low\"]\n",
    )
    .unwrap();
    let config = load(&path).unwrap();
    let provider = &config.providers[0];
    assert!(provider.dialect.annotations);
    assert_eq!(provider.owner_dialects["other"].efforts, ["low"]);
    patch_file(&path, json!({"defaultEffort": "low"})).unwrap();
    let file = fs_err::read_to_string(&path).unwrap();
    assert!(!file.contains("serviceErrors"), "{file}");
    assert!(file.contains("annotations = true"), "{file}");
    // A patch that still names it, from an older window, is taken too.
    patch_file(
        &path,
        json!({"providers": [{"id": "svc", "api": "responses", "baseUrl": "https://svc.example/v1", "dialect": {"serviceErrors": true}}]}),
    )
    .unwrap();
    assert!(
        !fs_err::read_to_string(&path)
            .unwrap()
            .contains("serviceErrors")
    );
}

#[test]
fn env_keys_map_to_camel_case_paths() {
    assert_eq!(crate::config::env_key("REVIEW__MODEL"), "review.model");
    assert_eq!(crate::config::env_key("POLICY__SHELL"), "policy.shell");
    assert_eq!(
        crate::config::env_key("HARNESS__COMPACTION_THRESHOLD"),
        "harness.compactionThreshold"
    );
    assert_eq!(crate::config::env_key("layout__mirror"), "layout.mirror");
}

#[test]
fn default_windows_match_provider_docs() {
    let config = Config::default();
    for (model, window) in [
        ("gemini-4-argon", 1_048_576),
        ("gemini-4-neon", 1_000_000),
        ("gemini-4-carbon", 1_000_000),
        ("gemini-4-hydrogen", 1_000_000),
        ("gemini-helium", 1_000_000),
        ("gemini-3.8-flash", 1_000_000),
        ("claude-opus-5-5", 1_000_000),
        ("claude-sonnet-5", 1_000_000),
        ("claude-opus-4-6", 1_000_000),
        ("claude-some-future-model", 1_000_000),
        ("claude-haiku-4-5", 200_000),
        ("claude-haiku-4-5-20251001", 200_000),
        ("claude-opus-4-5-20251101", 200_000),
        ("claude-sonnet-4-5-20250929", 200_000),
        ("gpt-5.5", 400_000),
        ("gpt-5.5-pro", 272_000),
        ("gpt-6-astra", 272_000),
        ("kimi-k2", 200_000),
        ("kimi-k3.1-pro", 200_000),
        ("moonshotai/Kimi-K3.1-Pro", 200_000),
    ] {
        assert_eq!(config.window(model, 0), window, "{model}");
    }
    assert_eq!(
        config
            .model_info("moonshotai/Kimi-K3.1-Pro")
            .context_windows,
        vec![200_000, 1_000_000]
    );
}

#[test]
fn k31_context_selections_survive_upgrade_and_rollback() {
    let current = Config::default();
    let mut previous = Config::default();
    for key in [
        "moonshotai/Kimi-K3.1-Pro",
        "gemini-3.8-flash",
        "gemini-4-*",
        "gemini-helium",
    ] {
        previous.models.remove(key);
    }

    for (model, expected_default) in [
        ("moonshotai/Kimi-K3.1-Pro", 200_000),
        ("gemini-4-neon", 1_000_000),
        ("gemini-4-carbon", 1_000_000),
        ("gemini-4-hydrogen", 1_000_000),
        ("gemini-helium", 1_000_000),
        ("gemini-3.8-flash", 1_000_000),
    ] {
        // Old hosts use the fallback tiers; saved explicit choices must resume.
        for window in previous.model_info(model).context_windows {
            current
                .validate_context_window(model, Some(window))
                .unwrap();
        }
        // Every new picker choice, including the default, is readable on rollback.
        for window in current.model_info(model).context_windows {
            previous
                .validate_context_window(model, Some(window))
                .unwrap();
        }
        assert_eq!(current.window(model, 0), expected_default, "{model}");
    }
    assert_eq!(
        current
            .model_info("moonshotai/Kimi-K3.1-Pro")
            .context_windows,
        vec![200_000, 1_000_000]
    );
    current
        .validate_context_window("moonshotai/Kimi-K3.1-Pro", Some(200_000))
        .unwrap();
    current
        .validate_context_window("moonshotai/Kimi-K3.1-Pro", Some(1_000_000))
        .unwrap();
}

#[test]
fn context_tiers_resolve_exact_longest_glob_and_default() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let config = patch_file(&path, json!({"models": {
        "custom-*": {"contextWindows": [120_000, 900_000]},
        "custom-fast-*": {"contextWindows": [80_000, 700_000]},
        "custom-fast-1": {"contextWindows": [160_000, 1_000_000], "windows": {"1000000": {"modelId": "custom-large", "header": "x-context-tier: large"}}}
    }})).unwrap();
    for (model, tiers) in [
        ("custom-new", vec![120_000, 900_000]),
        ("custom-fast-2", vec![80_000, 700_000]),
        ("custom-fast-1", vec![160_000, 1_000_000]),
        ("gpt-5.5", vec![400_000, 1_000_000]),
        ("unknown", vec![200_000, 1_000_000]),
    ] {
        assert_eq!(config.model_info(model).context_windows, tiers);
        assert_eq!(config.window(model, 0), tiers[0]);
        config.validate_context_window(model, None).unwrap();
        for tier in tiers {
            config.validate_context_window(model, Some(tier)).unwrap();
        }
        assert!(config.validate_context_window(model, Some(0)).is_err());
        assert!(config.validate_context_window(model, Some(13)).is_err());
    }
    let mapping = &config.model_info("custom-fast-1").windows["1000000"];
    assert_eq!(mapping.model_id.as_deref(), Some("custom-large"));
    assert_eq!(mapping.header.as_deref(), Some("x-context-tier: large"));
    assert_eq!(
        load(&path).unwrap().model_info("custom-fast-1").windows["1000000"],
        *mapping
    );
}

#[test]
fn only_gemini_models_preempt_a_model_call_for_a_steer() {
    use river_pilot_harness::SamplingSteer::{Preempt, Splice};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let config = patch_file(&path, json!({"defaultModel": "gpt-5.5"})).unwrap();
    for (model, steer) in [
        ("gemini-4-carbon", Preempt),
        ("gemini-4-argon", Preempt),
        ("gemini-3.8-flash", Preempt),
        ("claude-opus-5-5", Splice),
        ("gpt-6-astra", Splice),
        ("gpt-5.5", Splice),
    ] {
        assert_eq!(config.steering.sampling_steer(model), steer, "{model}");
        assert_eq!(
            Config::default().steering.sampling_steer(model),
            steer,
            "{model}"
        );
    }
    assert!(
        !fs_err::read_to_string(&path).unwrap().contains("steer"),
        "config.toml stays readable by builds without steering"
    );
    fs_err::write(
        dir.path().join("steering.toml"),
        "[models]\n\"gemini-4-argon\" = \"splice\"\n\"claude-*\" = \"preempt\"\n",
    )
    .unwrap();
    let config = load(&path).unwrap();
    assert_eq!(config.steering.sampling_steer("gemini-4-argon"), Splice);
    assert_eq!(config.steering.sampling_steer("gemini-4-carbon"), Preempt);
    assert_eq!(config.steering.sampling_steer("claude-opus-5-5"), Preempt);
    assert_eq!(config.steering.sampling_steer("gpt-6-astra"), Splice);
}

#[test]
fn only_gemini_and_kimi_models_wait_longer_for_dispatched_calls() {
    let defaults = Config::default();
    for model in [
        "claude-opus-5-5",
        "claude-sonnet-4-5",
        "gpt-6-astra",
        "gpt-5.5",
        "unknown",
    ] {
        assert_eq!(
            defaults.grace(model),
            Duration::from_millis(1500),
            "{model}"
        );
        assert!(!defaults.wakes_during_grace(model), "{model}");
    }
    for model in [
        "gemini-4-carbon",
        "gemini-4-argon",
        "gemini-3.8-flash",
        "kimi-k3.1-pro",
        "moonshotai/Kimi-K3.1-Pro",
        "KIMI-K2",
    ] {
        assert_eq!(defaults.grace(model), Duration::from_secs(10), "{model}");
        assert!(defaults.wakes_during_grace(model), "{model}");
    }
    let dir = tempfile::tempdir().unwrap();
    let config = patch_file(
        &dir.path().join("config.toml"),
        json!({"harness": {"graceMs": 900}}),
    )
    .unwrap();
    assert_eq!(config.grace("claude-opus-5-5"), Duration::from_millis(900));
    assert_eq!(config.grace("gpt-6-astra"), Duration::from_millis(900));
    assert_eq!(config.grace("gemini-4-carbon"), Duration::from_secs(10));
    assert_eq!(
        config.grace("moonshotai/Kimi-K3.1-Pro"),
        Duration::from_secs(10)
    );
    assert_eq!(config.grace("kimi-k3.1-pro"), Duration::from_secs(10));

    // A higher explicit graceMs wins over the 10 s floor.
    let higher = patch_file(
        &dir.path().join("config-high.toml"),
        json!({"harness": {"graceMs": 15_000}}),
    )
    .unwrap();
    assert_eq!(
        higher.grace("moonshotai/Kimi-K3.1-Pro"),
        Duration::from_secs(15)
    );

    // Provider prefixes are stripped before matching Kimi, so a provider named
    // `kimi` serving a non-Kimi model stays at the default grace, while a
    // provider-qualified Kimi reference gets the 10 s floor.
    let custom = Config {
        providers: vec![
            crate::provider::Provider::new(
                "kimi",
                crate::provider::Api::Responses,
                "https://example.invalid/v1",
                river_pilot_harness::Credential::None,
            ),
            crate::provider::Provider::new(
                "hosted",
                crate::provider::Api::Responses,
                "https://example.invalid/v1",
                river_pilot_harness::Credential::None,
            ),
        ],
        ..Config::default()
    };
    assert_eq!(custom.grace("kimi/gpt-5.5"), Duration::from_millis(1500));
    assert!(!custom.wakes_during_grace("kimi/gpt-5.5"));
    assert_eq!(
        custom.grace("hosted/moonshotai/Kimi-K3.1-Pro"),
        Duration::from_secs(10)
    );
    assert!(custom.wakes_during_grace("hosted/moonshotai/Kimi-K3.1-Pro"));
}

#[test]
fn context_tiers_migrate_global_fallbacks_without_changing_model_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(&path, "contextWindows = [800000, 1000000]\n[models.'gpt-special']\nwindow = 300000\n[models.'claude-custom']\ncontextWindows = [500000, 1000000]\n").unwrap();
    let config = load(&path).unwrap();
    assert_eq!(
        config.model_info("gpt-5.5").context_windows,
        [400_000, 800_000, 1_000_000]
    );
    assert_eq!(
        config.model_info("claude-new").context_windows,
        [1_000_000, 800_000]
    );
    assert_eq!(
        config.model_info("gpt-special").context_windows,
        [300_000, 800_000, 1_000_000]
    );
    assert_eq!(
        config.model_info("claude-custom").context_windows,
        [500_000, 1_000_000]
    );
    assert_eq!(
        config.model_info("unknown").context_windows,
        [200_000, 800_000, 1_000_000]
    );
    patch_file(&path, json!({"keepAwake": false})).unwrap();
    let saved: toml::Value = toml::from_str(&fs_err::read_to_string(&path).unwrap()).unwrap();
    assert!(saved.get("contextWindows").is_none());
    assert!(saved["models"]["gpt-special"].get("window").is_none());
    assert_eq!(load(&path).unwrap().window("gpt-special", 0), 300_000);
    assert!(
        serde_json::to_value(config)
            .unwrap()
            .get("contextWindows")
            .is_none()
    );
}

#[test]
fn legacy_context_migration_warns_once() {
    if config_subprocess("legacy_context_migration_warns_once", &[]) {
        return;
    }
    struct Warnings(Arc<AtomicUsize>);
    impl tracing::Subscriber for Warnings {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() == tracing::Level::WARN && metadata.target().ends_with("::config")
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, _: &tracing::Event<'_>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(&path, "contextWindows = [1000000]\n").unwrap();
    let warnings = Arc::new(AtomicUsize::new(0));
    tracing::subscriber::with_default(Warnings(warnings.clone()), || {
        load(&path).unwrap();
        load(&path).unwrap();
        patch_file(&path, json!({"keepAwake": false})).unwrap();
    });
    assert_eq!(warnings.load(Ordering::SeqCst), 1);
}

#[test]
fn context_tiers_reject_invalid_config_without_saving() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for entry in [
        json!({"contextWindows": []}),
        json!({"contextWindows": [0]}),
        json!({"contextWindows": [200_000, 200_000]}),
        json!({"contextWindows": [-1]}),
        json!({"contextWindows": [1.5]}),
        json!({"contextWindows": [200_000], "window": 300_000}),
        json!({"windows": {"oops": {"modelId": "large"}}}),
        json!({"windows": {"999999": {"modelId": "large"}}}),
        json!({"windows": {"1000000": {"modelId": " "}}}),
        json!({"windows": {"1000000": {"header": "invalid"}}}),
        json!({"windows": {"1000000": {"header": "x-tier: large\r\nx-other: bad"}}}),
    ] {
        assert!(
            patch_file(&path, json!({"models": {"gpt-5.5": entry.clone()}})).is_err(),
            "{entry}"
        );
        assert!(!path.exists(), "{entry}");
    }
    let config = patch_file(
        &path,
        json!({"models": {"claude-haiku-4-5*": {"contextWindows": [200_000]}}}),
    )
    .unwrap();
    assert!(config.model_info("claude-haiku-4-5").windows.is_empty());
}

#[test]
fn context_mapping_without_tiers_uses_the_models_native_default() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(
        &path,
        "[models.'gpt-new'.windows.1000000]\nmodelId = 'gpt-new-long'\n",
    )
    .unwrap();
    let config = load(&path).unwrap();
    assert_eq!(
        config.model_info("gpt-new").context_windows,
        [272_000, 1_000_000]
    );
    assert_eq!(
        config.model_info("gpt-new").windows["1000000"]
            .model_id
            .as_deref(),
        Some("gpt-new-long")
    );
}

#[test]
fn config_serializes_round_trip() {
    let config = Config {
        default_model: "gpt-5.5".into(),
        default_effort: "medium".into(),
        editor: Editor {
            font_size: 12.5,
            line_height: 1.25,
        },
        models: BTreeMap::from([(
            "gpt-5.5".to_owned(),
            crate::config::ModelInfo {
                context_windows: vec![400_000, 1_000_000],
                ..crate::config::ModelInfo::default()
            },
        )]),
        providers: crate::provider::defaults_where(|_| true),
        ..Config::default()
    };
    let mut file = toml::Value::try_from(&config).unwrap();
    file.as_table_mut().unwrap().remove("keybindings");
    file.as_table_mut().unwrap().remove("sendAfterTurn");
    file.as_table_mut().unwrap().remove("autoOverflowToWallet");
    file.as_table_mut().unwrap().remove("reviewEffort");
    file.as_table_mut().unwrap().remove("memory");
    file.as_table_mut().unwrap().remove("memoryAgent");
    file.as_table_mut().unwrap().remove("worktreeCleanup");
    file.as_table_mut().unwrap().remove("updates");
    file.as_table_mut().unwrap().remove("telemetry");
    file.as_table_mut().unwrap().remove("composer");
    file.as_table_mut().unwrap().remove("chat");
    file.as_table_mut().unwrap().remove("chatDirection");
    file.as_table_mut().unwrap().remove("chatTables");
    file.as_table_mut().unwrap().remove("titleBar");
    file.as_table_mut().unwrap().remove("sidebar");
    file.as_table_mut().unwrap().remove("sidebarTabs");
    file.as_table_mut().unwrap().remove("webLinks");
    file.as_table_mut().unwrap().remove("prLinks");
    file.as_table_mut().unwrap().remove("briefs");
    file.as_table_mut().unwrap().remove("statusBar");
    file.as_table_mut().unwrap().remove("webSearch");
    file.as_table_mut().unwrap().remove("webSearchMode");
    file.as_table_mut().unwrap().remove("hostAccess");
    file.as_table_mut().unwrap().remove("sharedDaemon");
    file.as_table_mut().unwrap().remove("nextMessage");
    file.as_table_mut().unwrap().remove("phones");
    file.as_table_mut().unwrap().remove("phonesMoved");
    let text = toml::to_string_pretty(&file).unwrap();
    let back: Config = toml::from_str(&text).unwrap();
    assert_eq!(back.default_effort, "medium");
    assert_eq!(back.editor.font_size, 12.5);
    assert_eq!(back.editor.line_height, 1.25);
    assert_eq!(
        json!(back.editor),
        json!({"fontSize": 12.5, "lineHeight": 1.25})
    );
    assert_eq!(back.window("gpt-5.5", 0), 400_000);
    let openai = back
        .providers
        .iter()
        .find(|provider| provider.id == "openai");
    assert_eq!(
        json!(openai.unwrap().credential),
        json!("env:OPENAI_API_KEY")
    );
}

#[test]
fn a_retired_remotes_table_loads_and_survives_unrelated_saves() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(
        &path,
        "defaultModel = \"gpt-5.5\"\n\n[remotes.box]\ndestination = \"devbox\"\nworkdir = \"/work\"\n",
    )
    .unwrap();
    let config = load(&path).unwrap();
    assert_eq!(config.default_model, "gpt-5.5");
    let saved = patch_file(&path, json!({"defaultEffort": "low"})).unwrap();
    assert_eq!(saved.default_effort, "low");
    let text = fs_err::read_to_string(&path).unwrap();
    assert!(
        text.contains("[remotes.box]"),
        "a rollback still finds it: {text}"
    );
    assert!(text.contains("destination = \"devbox\""), "{text}");
    assert!(text.contains("gpt-5.5"), "{text}");
}

#[test]
fn a_retired_remote_still_routes_daemon_commands() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(
        &path,
        "[remotes.box]\ndestination = \"user@server\"\nsshOptions = [\"-p\", \"2222\"]\n",
    )
    .unwrap();
    let box_remote = crate::config::retired_remote(&path, "box")
        .unwrap()
        .unwrap();
    assert_eq!(box_remote.destination.as_deref(), Some("user@server"));
    assert_eq!(box_remote.ssh_options, ["-p", "2222"]);
    assert!(
        crate::config::retired_remote(&path, "other")
            .unwrap()
            .is_none()
    );
    assert!(
        crate::config::retired_remote(&dir.path().join("missing.toml"), "box")
            .unwrap()
            .is_none()
    );
}

#[test]
fn environment_overrides_still_route_a_retired_remote() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(&path, "[remotes.box]\ndestination = \"file-host\"\n").unwrap();
    if config_subprocess(
        "environment_overrides_still_route_a_retired_remote",
        &[
            ("RIVER_PILOT_CONFIG_DIR", dir.path().as_os_str()),
            (
                "RIVER_PILOT_CONFIG_REMOTES__BOX__DESTINATION",
                std::ffi::OsStr::new("user@server"),
            ),
            (
                "RIVER_PILOT_CONFIG_REMOTES__ONLYENV__DESTINATION",
                std::ffi::OsStr::new("env-only-host"),
            ),
        ],
    ) {
        return;
    }
    let path = crate::config::file();
    let overridden = crate::config::retired_remote(&path, "box")
        .unwrap()
        .unwrap();
    assert_eq!(overridden.destination.as_deref(), Some("user@server"));
    let env_only = crate::config::retired_remote(&path, "onlyenv")
        .unwrap()
        .unwrap();
    assert_eq!(env_only.destination.as_deref(), Some("env-only-host"));
}

#[test]
fn hosts_live_in_their_own_file_and_name_the_default() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hosts.toml");
    assert_eq!(Hosts::load_from(&path).unwrap(), Hosts::default());
    let hosts = Hosts {
        default_host: "vm-ada".into(),
        hosts: vec![
            Host {
                name: "vm-ada".into(),
                workspace: "/home/ada/code/webapp".into(),
                command: Vec::new(),
                shared: false,
            },
            Host {
                name: "isolated".into(),
                workspace: String::new(),
                command: vec!["river-pilot".into(), "daemon".into(), "attach".into()],
                shared: false,
            },
        ],
    };
    hosts.save_to(&path).unwrap();
    assert_eq!(Hosts::load_from(&path).unwrap(), hosts);
    assert_eq!(
        hosts.host("vm-ada").map(|host| host.workspace.as_str()),
        Some("/home/ada/code/webapp")
    );
    let error = Hosts {
        default_host: "nowhere".into(),
        hosts: Vec::new(),
    }
    .save_to(&path)
    .unwrap_err();
    assert!(format!("{error:#}").contains("defaultHost"), "{error:#}");
}

/// A host whose ssh destination this test names, linked as a personal host.
fn host(name: &str) -> Host {
    Host {
        name: name.into(),
        ..Host::default()
    }
}

#[test]
fn hosts_load_skips_empty_tables_while_save_rejects_empty_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hosts.toml");
    fs_err::write(
        &path,
        "defaultHost = \"\"\n\n[[hosts]]\nname = \"team@team-box\"\n\n[[hosts]]\n\n[[hosts]]\nname = \"   \"\n",
    )
    .unwrap();
    let loaded = Hosts::load_from(&path).unwrap();
    assert_eq!(loaded.hosts.len(), 1);
    assert_eq!(loaded.hosts[0].name, "team@team-box");
    loaded.save_to(&path).unwrap();
    assert_eq!(Hosts::load_from(&path).unwrap(), loaded);

    let error = Hosts {
        default_host: String::new(),
        hosts: vec![host("")],
    }
    .save_to(&path)
    .unwrap_err();
    assert!(format!("{error:#}").contains("has no name"), "{error:#}");
}

#[test]
fn shared_hosts_live_in_sibling_file_keeping_legacy_hosts_toml_rollback_safe() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hosts.toml");
    let shared_path = Hosts::shared_file(&path);
    Hosts {
        default_host: "team@team-box".into(),
        hosts: vec![
            Host {
                workspace: "/home/ada/code/webapp".into(),
                ..host("vm-ada")
            },
            Host {
                workspace: "/home/team/code/webapp".into(),
                ..host("team@team-box")
            },
        ],
    }
    .save_to(&path)
    .unwrap();
    assert!(
        !shared_path.exists(),
        "no shared host, no shared-hosts.toml"
    );

    assert!(Hosts::mark_shared_at(&path, "team@team-box").unwrap());
    assert!(shared_path.exists());
    assert!(
        !Hosts::mark_shared_at(&path, "team@team-box").unwrap(),
        "a host already moved is left alone"
    );
    assert!(!Hosts::mark_shared_at(&path, "unknown").unwrap());

    // A build from before shared hosts reads only hosts.toml, and rejects a
    // defaultHost it does not list: it sees no shared host, and a default
    // it can read, so a rollback never dials one as a trusted host.
    let legacy_text = fs_err::read_to_string(&path).unwrap();
    assert!(
        !legacy_text.contains("team@team-box"),
        "the shared host leaves hosts.toml: {legacy_text}"
    );
    let legacy: Hosts = toml::from_str(&legacy_text).unwrap();
    assert_eq!(legacy.default_host, "");
    assert_eq!(
        legacy.hosts,
        vec![Host {
            workspace: "/home/ada/code/webapp".into(),
            ..host("vm-ada")
        }]
    );

    // This build reads both, with the default and which host is shared.
    let combined = Hosts::load_from(&path).unwrap();
    assert_eq!(combined.default_host, "team@team-box");
    assert_eq!(combined.hosts.len(), 2);
    assert!(!combined.host("vm-ada").unwrap().shared);
    let shared = combined.host("team@team-box").unwrap();
    assert!(shared.shared);
    assert_eq!(shared.workspace, "/home/team/code/webapp");

    // With no shared host left, shared-hosts.toml goes.
    let mut removed = combined;
    removed.hosts.retain(|host| host.name != "team@team-box");
    removed.default_host.clear();
    removed.save_to(&path).unwrap();
    assert!(!shared_path.exists());
    assert_eq!(Hosts::load_from(&path).unwrap().hosts.len(), 1);
}

/// A change of the hosts' files holds them from its read to its write, so
/// no other change, nor a read that would find a host in neither file
/// half-way through a move, comes in between.
#[test]
fn a_change_of_the_hosts_files_holds_them_from_read_to_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hosts.toml");
    let held = Hosts::update_at(&path, |_| {
        Ok((false, crate::config::HOSTS_SAVES.try_lock().is_none()))
    })
    .unwrap();
    assert!(held, "the edit runs while the hosts' files are held");
}

#[test]
fn concurrent_mark_shared_and_settings_updates_never_revert_or_resurrect_hosts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hosts.toml");
    Hosts {
        default_host: String::new(),
        hosts: vec![host("vm-ada"), host("team@team-box"), host("remove-me")],
    }
    .save_to(&path)
    .unwrap();

    let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
    let migrate = {
        let (path, barrier) = (path.clone(), barrier.clone());
        std::thread::spawn(move || {
            barrier.wait();
            for _ in 0..20 {
                Hosts::mark_shared_at(&path, "team@team-box").unwrap();
                Hosts::mark_shared_at(&path, "remove-me").unwrap();
            }
        })
    };
    let default = {
        let (path, barrier) = (path.clone(), barrier.clone());
        std::thread::spawn(move || {
            barrier.wait();
            for round in 0..20 {
                let default = if round % 2 == 0 { "vm-ada" } else { "" };
                Hosts::update_at(&path, |hosts| {
                    hosts.default_host = default.to_owned();
                    Ok((true, ()))
                })
                .unwrap();
            }
        })
    };
    let remove = {
        let (path, barrier) = (path.clone(), barrier.clone());
        std::thread::spawn(move || {
            barrier.wait();
            Hosts::update_at(&path, |hosts| {
                hosts.hosts.retain(|host| host.name != "remove-me");
                if hosts.default_host == "remove-me" {
                    hosts.default_host.clear();
                }
                Ok((true, ()))
            })
            .unwrap();
        })
    };
    barrier.wait();
    migrate.join().unwrap();
    default.join().unwrap();
    remove.join().unwrap();

    let combined = Hosts::load_from(&path).unwrap();
    assert!(
        combined.host("remove-me").is_none(),
        "a move to shared-hosts.toml never brings back a removed host"
    );
    assert!(
        combined.host("team@team-box").unwrap().shared,
        "a change of the default host never makes a shared host personal again"
    );
    let legacy_text = fs_err::read_to_string(&path).unwrap();
    assert!(
        !legacy_text.contains("team@team-box") && !legacy_text.contains("remove-me"),
        "hosts.toml holds neither the moved nor the removed host: {legacy_text}"
    );
}

#[test]
fn partial_shared_migration_is_repaired_and_rollback_default_host_edits_win() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hosts.toml");
    let shared_path = Hosts::shared_file(&path);

    // A move cut short: team@team-box in both files, the default in
    // shared-hosts.toml.
    fs_err::write(
        &path,
        "defaultHost = \"\"\n\n[[hosts]]\nname = \"vm-ada\"\n\n[[hosts]]\nname = \"team@team-box\"\n",
    )
    .unwrap();
    fs_err::write(
        &shared_path,
        "defaultHost = \"team@team-box\"\n\n[[hosts]]\nname = \"team@team-box\"\n",
    )
    .unwrap();
    let loaded = Hosts::load_from(&path).unwrap();
    assert_eq!(loaded.hosts.len(), 2, "one host, though in both files");
    assert!(loaded.host("team@team-box").unwrap().shared);

    // Moving it again finishes the move.
    assert!(Hosts::mark_shared_at(&path, "team@team-box").unwrap());
    let repaired = fs_err::read_to_string(&path).unwrap();
    assert!(
        !repaired.contains("team@team-box"),
        "the move takes the host out of hosts.toml: {repaired}"
    );
    assert_eq!(
        Hosts::load_from(&path).unwrap().default_host,
        "team@team-box"
    );

    // After a rollback, an older build makes the personal host vm-ada the
    // default, writing only hosts.toml: that choice wins after the upgrade,
    // and saving clears the stale one in shared-hosts.toml.
    fs_err::write(
        &path,
        "defaultHost = \"vm-ada\"\n\n[[hosts]]\nname = \"vm-ada\"\n",
    )
    .unwrap();
    let upgraded = Hosts::load_from(&path).unwrap();
    assert_eq!(upgraded.default_host, "vm-ada");
    upgraded.save_to(&path).unwrap();
    let shared_after = fs_err::read_to_string(&shared_path).unwrap();
    assert!(
        shared_after.contains("defaultHost = \"\""),
        "saving clears the stale default in shared-hosts.toml: {shared_after}"
    );
}

#[test]
fn a_rollback_that_makes_this_machine_the_default_wins_over_a_shared_default() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hosts.toml");
    let shared_path = Hosts::shared_file(&path);
    Hosts {
        default_host: "team@team-box".into(),
        hosts: vec![
            host("vm-ada"),
            Host {
                shared: true,
                ..host("team@team-box")
            },
        ],
    }
    .save_to(&path)
    .unwrap();
    assert_eq!(
        Hosts::load_from(&path).unwrap().default_host,
        "team@team-box"
    );
    // Written in the same clock tick, the two files can share a time:
    // shared-hosts.toml, written last, then counts as the newer.
    let written = std::time::SystemTime::now();
    let at = |file: &std::path::Path, time| {
        fs_err::File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(time)
            .unwrap();
    };
    at(&path, written);
    at(&shared_path, written);
    assert_eq!(
        Hosts::load_from(&path).unwrap().default_host,
        "team@team-box"
    );
    // An older build makes this machine (`""`) the default: it writes only
    // hosts.toml, which is then the newer file, and its choice wins.
    fs_err::write(
        &path,
        "defaultHost = \"\"\n\n[[hosts]]\nname = \"vm-ada\"\n",
    )
    .unwrap();
    at(&path, written + std::time::Duration::from_secs(1));
    assert_eq!(Hosts::load_from(&path).unwrap().default_host, "");
}

#[test]
fn editor_patches_merge_defaults_and_round_trip_fractional_values() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested/config.toml");
    let config = patch_file(&path, json!({"editor": {"fontSize": 12.5}})).unwrap();
    assert_eq!(config.editor.font_size, 12.5);
    assert_eq!(config.editor.line_height, 1.1);
    patch_file(&path, json!({"editor": {"lineHeight": 1.25}})).unwrap();
    let config = load(&path).unwrap();
    assert_eq!(config.editor.font_size, 12.5);
    assert_eq!(config.editor.line_height, 1.25);
    for (font_size, line_height) in [(8.0, 1.0), (32.0, 2.0)] {
        patch_file(
            &path,
            json!({"editor": {"fontSize": font_size, "lineHeight": line_height}}),
        )
        .unwrap();
        let config = load(&path).unwrap();
        assert_eq!(config.editor.font_size, font_size);
        assert_eq!(config.editor.line_height, line_height);
    }
}

#[test]
fn invalid_editor_values_reject_patches_without_writing_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for (field, values) in [
        ("fontSize", [json!(7.9), json!(32.1), json!("large")]),
        ("lineHeight", [json!(0.9), json!(2.1), json!("dense")]),
    ] {
        for value in values {
            let patch = json!({"editor": {field: value}});
            assert!(patch_file(&path, patch.clone()).is_err(), "{patch}");
            assert!(!path.exists(), "{patch}");
            let original = "[editor]\nfontSize = 12.5\nlineHeight = 1.25\n";
            fs_err::write(&path, original).unwrap();
            assert!(patch_file(&path, patch.clone()).is_err(), "{patch}");
            assert_eq!(fs_err::read_to_string(&path).unwrap(), original);
            fs_err::remove_file(&path).unwrap();
        }
    }
}

#[test]
fn invalid_editor_toml_rejects_out_of_range_and_nonfinite_values() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for (field, values) in [
        ("fontSize", ["7.9", "32.1", "nan", "inf", "-inf"]),
        ("lineHeight", ["0.9", "2.1", "nan", "inf", "-inf"]),
    ] {
        for value in values {
            let text = format!("[editor]\n{field} = {value}\n");
            fs_err::write(&path, &text).unwrap();
            let error = format!("{:#}", load(&path).unwrap_err());
            assert!(error.contains(field), "{text}: {error}");
            assert_eq!(fs_err::read_to_string(&path).unwrap(), text);
        }
    }
}

#[test]
fn defaults_call_each_provider_directly_with_the_users_own_key() {
    let config = Config::default();
    assert_eq!(config.window("muse-wonder-1.0", 0), 1_048_576);
    // Those the environment sets up (`crate::provider::defaults`), of these.
    assert_eq!(config.providers, crate::provider::defaults());
    assert_eq!(config.provider_source, crate::provider::Source::Given);
    let every = crate::provider::defaults_where(|_| true);
    let providers: Vec<(&str, &str, Credential)> = every
        .iter()
        .map(|provider| {
            (
                provider.id.as_str(),
                provider.base_url.as_str(),
                provider.credential.clone(),
            )
        })
        .collect();
    // ChatGPT's sign-in leads where the build has it (`RIVER_PILOT_PROVIDER_SIGNIN`).
    let chatgpt = cfg!(river_pilot_chatgpt_sign_in).then(|| {
        (
            "chatgpt",
            "https://chatgpt.com/backend-api/codex",
            Credential::Session("chatgpt".into()),
        )
    });
    let keyed = [
        (
            "openrouter",
            "https://openrouter.ai/api/v1",
            Credential::Env("OPENROUTER_API_KEY".into()),
        ),
        (
            "openai",
            "https://api.openai.com/v1",
            Credential::Env("OPENAI_API_KEY".into()),
        ),
        (
            "anthropic",
            "https://api.anthropic.com/v1",
            Credential::Env("ANTHROPIC_API_KEY".into()),
        ),
        (
            "google",
            "https://generativelanguage.googleapis.com/v1beta",
            Credential::Env("GEMINI_API_KEY".into()),
        ),
    ];
    assert_eq!(
        providers,
        chatgpt.into_iter().chain(keyed).collect::<Vec<_>>()
    );
}

#[test]
fn a_file_that_names_no_providers_takes_the_defaults_and_one_that_does_keeps_its_own() {
    use crate::provider::Source;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for (text, source) in [
        ("", Source::Defaults),
        ("defaultEffort = \"low\"\n", Source::Defaults),
        ("providers = []\n", Source::Saved),
        (
            "[[providers]]\nid = \"local\"\napi = \"chat\"\nbaseUrl = \"http://127.0.0.1:1/v1\"\n",
            Source::Saved,
        ),
    ] {
        fs_err::write(&path, text).unwrap();
        let config = load(&path).unwrap();
        assert_eq!(config.provider_source, source, "{text:?}");
        if source == Source::Defaults {
            assert_eq!(config.providers, crate::provider::defaults(), "{text:?}");
        }
    }
    assert!(load(&path).unwrap().providers[0].id == "local");
    assert!(
        patch_file(&path, json!({"providers": []}))
            .unwrap()
            .providers
            .is_empty()
    );
}

#[test]
fn a_conditional_patch_writes_only_while_the_file_holds_what_it_was_made_for() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(&path, "defaultModel = \"first\"\n").unwrap();
    let saved = load(&path).unwrap();
    // A save lands while the patch is being worked out.
    patch_file(&path, json!({"defaultModel": "chosen-meanwhile"})).unwrap();
    let skipped = patch_file_where(&path, json!({"defaultModel": "stale"}), |now| {
        now.default_model == saved.default_model
    })
    .unwrap();
    assert!(skipped.is_none());
    assert_eq!(load(&path).unwrap().default_model, "chosen-meanwhile");
    let written = patch_file_where(&path, json!({"defaultModel": "fresh"}), |now| {
        now.default_model == "chosen-meanwhile"
    })
    .unwrap()
    .unwrap();
    assert_eq!(written.default_model, "fresh");
    assert_eq!(load(&path).unwrap().default_model, "fresh");
}

#[test]
fn providers_round_trip_in_order_and_replace_the_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let local = json!({
        "id": "local",
        "name": "Local",
        "api": "chat",
        "baseUrl": "http://127.0.0.1:11434/v1",
        "credential": "none",
    });
    let saved = patch_file(
        &path,
        json!({"providers": [local, {"id": "openai", "preset": "openai", "api": "responses",
            "baseUrl": "https://api.openai.com/v1", "credential": "env:OPENAI_API_KEY",
            "dialect": {"hostedSearch": true, "efforts": ["low", "high"]}}]}),
    )
    .unwrap();
    let ids: Vec<&str> = saved.providers.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["local", "openai"]);
    assert_eq!(saved.providers[0].api, crate::provider::Api::Chat);
    assert!(saved.providers[1].dialect.hosted_search);
    assert_eq!(saved.providers[1].dialect.efforts, ["low", "high"]);
    assert_eq!(load(&path).unwrap().providers, saved.providers);
    for (bad, expected) in [
        (
            json!([{"id": "Bad", "api": "chat", "baseUrl": "https://x.example"}]),
            "valid provider id",
        ),
        (
            json!([{"id": "a", "api": "fax", "baseUrl": "https://x.example"}]),
            "unknown variant",
        ),
        (
            json!([{"id": "a", "api": "chat", "baseUrl": "https://x.example", "credential": "tailnet"}]),
            "invalid credential",
        ),
        (
            json!([{"id": "a", "api": "chat", "baseUrl": "https://x.example"}, {"id": "a", "api": "chat", "baseUrl": "https://y.example"}]),
            "more than once",
        ),
    ] {
        let error = format!(
            "{:#}",
            patch_file(&path, json!({"providers": bad})).unwrap_err()
        );
        assert!(error.contains(expected), "{error}");
    }
    assert_eq!(load(&path).unwrap().providers, saved.providers);
}

#[test]
fn env_overrides_reach_nested_camel_case_fields() {
    if config_subprocess(
        "env_overrides_reach_nested_camel_case_fields",
        &[("RIVER_PILOT_CONFIG_HARNESS__SLURP_MS", OsStr::new("7"))],
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let config = load(&path).unwrap();
    assert_eq!(config.harness.slurp_ms, 7);
}

#[test]
fn patched_values_serialize_to_toml_and_reload() {
    let merged = json!({
        "defaultModel": "gpt-5.5",
        "models": {"gpt-5.5": {"window": 400000}},
        "keys": {"new_thread": "mod+."},
        "contextWindows": [1000000],
        "providers": [{"id": "keyed", "api": "chat", "baseUrl": "https://api.example/v1", "credential": "token:abc"}],
    });
    let text = toml::to_string_pretty(&merged).unwrap();
    assert!(text.contains("[models.\"gpt-5.5\"]"), "{text}");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(&path, text).unwrap();
    let config = load(&path).unwrap();
    assert_eq!(config.window("gpt-5.5", 0), 400_000);
    assert_eq!(json!(config.providers[0].credential), json!("token:abc"));
    assert_eq!(
        config.model_info("gpt-5.5").context_windows,
        vec![400_000, 1_000_000]
    );
}

#[test]
fn config_directory_selector_is_not_parsed_as_a_setting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(
        &path,
        "defaultModel = \"claude-fable-5-1\"\n\n[policy]\nshell = \"ask\"\n",
    )
    .unwrap();
    if config_subprocess(
        "config_directory_selector_is_not_parsed_as_a_setting",
        &[("RIVER_PILOT_CONFIG_DIR", dir.path().as_os_str())],
    ) {
        return;
    }
    let path = crate::config::file();
    let config = load(&path).unwrap();
    assert_eq!(
        crate::config::directory(),
        std::path::PathBuf::from(std::env::var_os("RIVER_PILOT_CONFIG_DIR").unwrap())
    );
    assert_eq!(config.default_model, "claude-fable-5-1");
    assert_eq!(config.policy.shell, Auto::Ask);
}

#[test]
fn river_pilot_home_keeps_config_under_the_profile() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("profile");
    let other = root.path().join("other-config");
    if config_subprocess(
        "river_pilot_home_keeps_config_under_the_profile",
        &[
            ("RIVER_PILOT_HOME", home.as_os_str()),
            ("RIVER_PILOT_CONFIG_DIR", other.as_os_str()),
        ],
    ) {
        return;
    }
    let home = std::path::PathBuf::from(std::env::var_os("RIVER_PILOT_HOME").unwrap());
    assert_eq!(crate::config::directory(), home.join("config"));
    assert_eq!(crate::config::file(), home.join("config/config.toml"));
}

#[test]
fn patching_one_setting_keeps_environment_overrides_effective() {
    let endpoint = "override-model";
    if config_subprocess(
        "patching_one_setting_keeps_environment_overrides_effective",
        &[("RIVER_PILOT_CONFIG_REVIEW__MODEL", OsStr::new(endpoint))],
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = fs_err::canonicalize(dir.path())
        .unwrap()
        .join("config.toml");
    let original = "[review]\nmodel = \"file-model\"\n";
    fs_err::write(&path, original).unwrap();
    let patched = patch_file(&path, json!({"layout": {"mirror": true}})).unwrap();
    assert!(patched.layout.mirror);
    assert_eq!(patched.review.model, endpoint);
    // What the config watcher's reload reads (`config::reload` loads the file).
    let reloaded = load(&path).unwrap();
    assert!(reloaded.layout.mirror);
    assert_eq!(reloaded.review.model, endpoint);
    let file: toml::Value = toml::from_str(&fs_err::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(file["review"]["model"].as_str(), Some("file-model"));
}

fn config_subprocess(test: &str, environment: &[(&str, &OsStr)]) -> bool {
    if std::env::var("RIVER_PILOT_TEST_CONFIG_CASE").as_deref() == Ok(test) {
        return false;
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    river_pilot_harness::fixture::without_profile(&mut command);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("RIVER_PILOT_CONFIG_") {
            command.env_remove(key);
        }
    }
    let output = command
        .args([&format!("config_tests::{test}"), "--exact", "--nocapture"])
        .env("RIVER_PILOT_TEST_CONFIG_CASE", test)
        .envs(environment.iter().copied())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{test}: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    true
}

#[test]
fn patches_replace_the_file_in_place_through_symlinks_and_keep_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("dotfiles/config.toml");
    fs_err::create_dir_all(real.parent().unwrap()).unwrap();
    fs_err::write(&real, "defaultEffort = \"low\"\n").unwrap();
    fs_err::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = dir.path().join("config.toml");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let config = crate::config::patch_file(&link, json!({"keepAwake": false})).unwrap();
    assert!(!config.keep_awake);
    assert_eq!(config.default_effort, "low");
    assert!(
        fs_err::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let text = fs_err::read_to_string(&real).unwrap();
    assert!(
        text.contains("keepAwake = false") && text.contains("defaultEffort = \"low\""),
        "{text}"
    );
    assert_eq!(
        fs_err::metadata(&real).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let mut entries: Vec<_> = fs_err::read_dir(real.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    entries.sort();
    assert_eq!(entries, ["config.toml"], "no temporary file is left behind");
}

#[test]
fn overlapping_saves_keep_every_change_and_leave_no_staging_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::thread::scope(|scope| {
        for index in 0..8u64 {
            let path = &path;
            scope.spawn(move || {
                patch_file(
                    path,
                    json!({"models": {format!("model-{index}"): {"window": 1_000 + index}}}),
                )
                .unwrap();
            });
        }
    });
    let config = load(&path).unwrap();
    for index in 0..8u64 {
        assert_eq!(config.window(&format!("model-{index}"), 0), 1_000 + index);
    }
    let entries: Vec<_> = fs_err::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries, ["config.toml"]);
}

#[test]
fn a_config_written_for_the_warp_board_still_loads() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs_err::write(
        &path,
        "boards = true\nkeepAwake = false\n\n[keys]\nopen_board = \"mod+shift+b\"\n",
    )
    .unwrap();
    let config = load(&path).unwrap();
    assert!(!config.keep_awake, "the rest of the file still applies");
    assert_eq!(config.keys["open_daily"], "mod+shift+b");

    patch_file(&path, json!({"daily": true})).unwrap();
    let saved = fs_err::read_to_string(&path).unwrap();
    assert!(
        !saved.contains("boards") && !saved.contains("open_board"),
        "{saved}"
    );
    let config = load(&path).unwrap();
    assert!(config.daily);
    assert_eq!(config.keys["open_daily"], "mod+shift+b");
}

#[derive(Default)]
struct ConfigEvents(AtomicUsize);

impl crate::app::Events for ConfigEvents {
    fn emit(&self, name: &str, _payload: serde_json::Value) -> anyhow::Result<()> {
        if name == "river-pilot-config" {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

/// Reading `config.toml` reports an access event on Linux; a reload reads the
/// file again, so treating that as a change reloads forever and floods every
/// client with `river-pilot-config`. The config watcher's own handling
/// (`WatchedSettings::handle`) takes each event the system reports for the
/// folder, in the order it reports them: once it has handled the event of a
/// file written after some reads (a barrier), it has handled theirs too.
#[test]
fn reading_the_config_file_never_reloads_it() {
    let dir = tempfile::tempdir().unwrap();
    let directory = fs_err::canonicalize(dir.path()).unwrap();
    if config_subprocess(
        "reading_the_config_file_never_reloads_it",
        &[("RIVER_PILOT_CONFIG_DIR", directory.as_os_str())],
    ) {
        return;
    }
    let directory = crate::config::directory();
    let path = directory.join("config.toml");
    fs_err::write(&path, "keepAwake = false\n").unwrap();
    let store = directory.join("store");
    fs_err::create_dir_all(&store).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let events = Arc::new(ConfigEvents::default());
    let core = crate::app::Core::new(
        Arc::new(
            crate::app::State::new(
                crate::app::Install {
                    root: store.clone(),
                    resource_dir: store.clone(),
                    system_config_dir: store.clone(),
                    version: "test".into(),
                },
                crate::store::Store::open(&store).unwrap(),
                Config::default(),
                None,
            )
            .unwrap(),
        ),
        events.clone(),
        Arc::new(crate::app::NoopPlatform),
    );
    let settings = crate::config::WatchedSettings::beside(&path);
    let (seen, handled) = mpsc::channel();
    let watching = core.clone();
    let mut watcher =
        crate::dir_watch::DirWatcher::new(move |event: notify::Result<notify::Event>| {
            if let Ok(event) = event {
                settings.handle(&watching, &event);
                let _ = seen.send(event.paths);
            }
        })
        .unwrap();
    watcher
        .watch(&directory, RecursiveMode::NonRecursive)
        .unwrap();
    // Writes the file `name` beside the settings and waits until the watcher
    // has handled its event, and so every event before it.
    let barrier = |name: &str| {
        let at = directory.join(name);
        fs_err::write(&at, "").unwrap();
        while !handled
            .recv_timeout(STEP)
            .expect("waiting for the watcher to report a file written beside the settings")
            .contains(&at)
        {}
    };
    for _ in 0..5 {
        fs_err::read_to_string(&path).unwrap();
    }
    barrier("after-the-reads");
    assert_eq!(
        events.0.load(Ordering::SeqCst),
        0,
        "a read reloaded the config"
    );

    patch_file(&path, json!({"defaultEffort": "low"})).unwrap();
    barrier("after-the-change");
    let settled = events.0.load(Ordering::SeqCst);
    assert!(settled > 0, "a change never reloaded the config");
    // The reload read the settings before the last barrier was written, so
    // a reload those reads started would come before its event.
    barrier("after-the-reload");
    assert_eq!(
        events.0.load(Ordering::SeqCst),
        settled,
        "one change kept reloading the config"
    );
}

/// The settings broadcasts (`river-pilot-config`) a core makes, as it makes them.
struct SettingsBroadcasts(mpsc::Sender<serde_json::Value>);

impl crate::app::Events for SettingsBroadcasts {
    fn emit(&self, name: &str, payload: serde_json::Value) -> anyhow::Result<()> {
        if name == "river-pilot-config" {
            let _ = self.0.send(payload);
        }
        Ok(())
    }
}

/// The deadline of the tests of the real watcher, for each single step a
/// test waits for that has no barrier of its own: one event or pass, never a
/// chain of them. Where the watcher settles, a test waits on its barriers
/// (`settle`), not on time: a pass that moves the FSEvents watch starts a
/// stream, which under heavy load takes seconds, as `fseventsd` answers in
/// turn.
const STEP: Duration = Duration::from_secs(5);

/// A core holding the settings as loaded from the config folder, with its
/// config watcher started and settled (`quiet`): on macOS, the pass that
/// counts the folders FSEvents watches once its watch reports has run. And
/// the settings broadcasts it makes from then on. For a test in its own
/// process (`config_subprocess`), inside a runtime.
fn watching_core(root: &std::path::Path) -> (crate::app::Core, mpsc::Receiver<serde_json::Value>) {
    let (sent, heard) = mpsc::channel();
    let core = crate::session_tests::core_with(root, Arc::new(SettingsBroadcasts(sent))).unwrap();
    *core.state.config.lock() = load(&crate::config::file()).unwrap();
    crate::config::watch(&core).unwrap();
    quiet(&core, &heard);
    (core, heard)
}

/// Waits until the config watcher has settled (`settle`), on its own
/// barriers and no clock, and checks that it broadcast the settings with the
/// editor's font size at `size` on the way.
fn broadcast_with_font_size(
    core: &crate::app::Core,
    heard: &mpsc::Receiver<serde_json::Value>,
    size: f64,
    what: &str,
) {
    settle(core);
    let sizes: Vec<_> = heard
        .try_iter()
        .map(|payload| payload["editor"]["fontSize"].as_f64())
        .collect();
    assert!(
        sizes.contains(&Some(size)),
        "no settings broadcast for {what}: {sizes:?}"
    );
}

/// `text` as `path`'s new contents, in one rename, as an editor saves it.
fn save_by_rename(path: &std::path::Path, text: &str) {
    let staging = path.with_file_name(".saving.tmp");
    fs_err::write(&staging, text).unwrap();
    fs_err::rename(&staging, path).unwrap();
}

fn font_size(size: f64) -> String {
    format!("[editor]\nfontSize = {size:?}\n")
}

/// The config watcher matches the settings paths and an event's path with
/// their folders resolved on both sides: one event names a settings file
/// through links (as Linux reports it under a folder watched through one),
/// another under its resolved folder (as macOS reports it). Every link on
/// the way to the settings folder or from a settings file, and the file it
/// leads to, counts as well. No watcher takes part.
#[test]
fn the_config_watcher_matches_settings_with_their_folders_resolved() {
    use notify::event::{AccessKind, AccessMode, DataChange, EventKind, ModifyKind};
    let dir = tempfile::tempdir().unwrap();
    let actual = dir.path().join("actual");
    // A link the whole path goes through, as macOS's /var does.
    let via = dir.path().join("via");
    std::os::unix::fs::symlink(&actual, &via).unwrap();
    fs_err::create_dir_all(actual.join("real")).unwrap();
    fs_err::create_dir_all(actual.join("dotfiles")).unwrap();
    // The settings folder is a link, and one settings file leads elsewhere.
    std::os::unix::fs::symlink("real", actual.join("settings")).unwrap();
    fs_err::write(actual.join("dotfiles/chat.toml"), "").unwrap();
    std::os::unix::fs::symlink("../dotfiles/chat.toml", actual.join("real/chat.toml")).unwrap();
    // A link to itself ends the search, rather than looping.
    std::os::unix::fs::symlink("composer.toml", actual.join("real/composer.toml")).unwrap();
    // A link into folders not made yet is watched for from the nearest one.
    std::os::unix::fs::symlink(
        "../missing/deeper/memory.toml",
        actual.join("real/memory.toml"),
    )
    .unwrap();
    let settings = crate::config::WatchedSettings::beside(&via.join("settings/config.toml"));
    let resolved = fs_err::canonicalize(&actual).unwrap();
    let above = fs_err::canonicalize(dir.path()).unwrap();
    assert_eq!(
        settings.folders(),
        [
            &above,
            &resolved,
            &resolved.join("dotfiles"),
            &resolved.join("real")
        ],
        "the settings folder, where its link is, where a settings file leads, \
         and the folder each of those is in"
    );
    let changed = |path: std::path::PathBuf| {
        settings.matches(
            &notify::Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Any)))
                .add_path(path),
        )
    };
    for path in [
        via.join("settings/config.toml"),
        resolved.join("real/config.toml"),
        via.join("settings/chat.toml"),
        resolved.join("real/chat.toml"),
        via.join("dotfiles/chat.toml"),
        resolved.join("dotfiles/chat.toml"),
        via.join("settings"),
        resolved.join("settings"),
        via.join("real/memory.toml"),
        resolved.join("missing"),
        via.join("missing"),
        resolved.join("real"),
        resolved.join("dotfiles"),
        resolved.clone(),
    ] {
        assert!(
            changed(path.clone()),
            "{} is a settings path",
            path.display()
        );
    }
    for path in [
        resolved.join("real/notes.txt"),
        resolved.join("real/telemetry.toml"),
        resolved.join("dotfiles/other.toml"),
        resolved.join("config.toml"),
        resolved.join("missing/deeper"),
        dir.path().join("elsewhere/config.toml"),
    ] {
        assert!(
            !changed(path.clone()),
            "{} is no settings path",
            path.display()
        );
    }
    assert!(
        !settings.matches(
            &notify::Event::new(EventKind::Access(AccessKind::Open(AccessMode::Any)))
                .add_path(resolved.join("real/config.toml"))
        ),
        "a read is no change"
    );
}

/// A change written through a settings folder that is a link (a dotfile
/// manager's) reaches the settings: the real watcher reports it, and the
/// settings are broadcast.
#[test]
fn the_config_watcher_notices_a_change_through_a_linked_settings_folder() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    if config_subprocess(
        "the_config_watcher_notices_a_change_through_a_linked_settings_folder",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let real = settings.parent().unwrap().join("dotfiles");
    fs_err::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(&real, &settings).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    save_by_rename(&settings.join("config.toml"), &font_size(12.0));
    broadcast_with_font_size(&core, &heard, 12.0, "a change through the linked folder");
    core.state.watcher.lock().take();
}

/// On macOS `/var` is a link to `/private/var`, and the system reports a
/// change there under the resolved path: a settings folder under it (as a
/// temporary folder is) still has its changes noticed.
#[cfg(target_os = "macos")]
#[test]
fn the_config_watcher_notices_a_change_in_a_settings_folder_under_var() {
    let dir = tempfile::Builder::new().tempdir_in("/var/tmp").unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_notices_a_change_in_a_settings_folder_under_var",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    assert_ne!(
        fs_err::canonicalize(&settings).unwrap(),
        settings,
        "the settings folder is named through /var, a link"
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    save_by_rename(&settings.join("config.toml"), &font_size(12.0));
    broadcast_with_font_size(&core, &heard, 12.0, "a change under /var");
    core.state.watcher.lock().take();
}

/// A settings folder that is a link, repointed to another folder (a dotfile
/// manager switching sets): the settings there apply once the watcher has
/// followed the link there (`config::Handled::Moved`), so every change made
/// there after they apply is the watcher's to notice, not a reload's for
/// the repointing.
#[test]
fn the_config_watcher_follows_a_repointed_settings_folder_link() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    if config_subprocess(
        "the_config_watcher_follows_a_repointed_settings_folder_link",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    for (folder, size) in [("first", 12.0), ("second", 13.0)] {
        fs_err::create_dir_all(base.join(folder)).unwrap();
        fs_err::write(base.join(folder).join("config.toml"), font_size(size)).unwrap();
    }
    std::os::unix::fs::symlink("first", &settings).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    // Repointed in one rename, as `ln -sfn` does.
    std::os::unix::fs::symlink("second", base.join("settings.next")).unwrap();
    fs_err::rename(base.join("settings.next"), &settings).unwrap();
    broadcast_with_font_size(&core, &heard, 13.0, "the repointed link's settings");
    save_by_rename(&settings.join("config.toml"), &font_size(14.0));
    broadcast_with_font_size(&core, &heard, 14.0, "a change in the new folder");
    save_by_rename(&settings.join("config.toml"), &font_size(15.0));
    broadcast_with_font_size(&core, &heard, 15.0, "a later change in the new folder");
    core.state.watcher.lock().take();
}

/// A settings file that is a link to a file outside the settings folder (a
/// dotfile manager's): an edit written through it changes only that file,
/// which the watcher watches too. Repointed to another file elsewhere, the
/// new file's settings apply once the watcher has followed the link there,
/// so later edits of the new file are noticed.
#[test]
fn the_config_watcher_follows_a_linked_settings_file_to_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_follows_a_linked_settings_file_to_its_file",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    for (folder, size) in [("first", 12.0), ("second", 13.0)] {
        fs_err::create_dir_all(base.join(folder)).unwrap();
        fs_err::write(base.join(folder).join("config.toml"), font_size(size)).unwrap();
    }
    let config = settings.join("config.toml");
    std::os::unix::fs::symlink(base.join("first/config.toml"), &config).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    // Written in place through the link, as an editor writes a link's file.
    fs_err::write(&config, font_size(14.0)).unwrap();
    broadcast_with_font_size(&core, &heard, 14.0, "an edit through the linked file");
    std::os::unix::fs::symlink(
        base.join("second/config.toml"),
        settings.join("config.next"),
    )
    .unwrap();
    fs_err::rename(settings.join("config.next"), &config).unwrap();
    broadcast_with_font_size(&core, &heard, 13.0, "the repointed link's file");
    fs_err::write(&config, font_size(15.0)).unwrap();
    broadcast_with_font_size(&core, &heard, 15.0, "an edit of the new file");
    fs_err::write(&config, font_size(16.0)).unwrap();
    broadcast_with_font_size(&core, &heard, 16.0, "a later edit of the new file");
    core.state.watcher.lock().take();
}

/// Waits until the config watcher's backend has handled every event it has
/// read, and its follower has run every pass those asked for: a change made
/// after is noticed by a watch, never read by a pass still to run. Then
/// drops the broadcasts made so far.
fn quiet(core: &crate::app::Core, heard: &mpsc::Receiver<serde_json::Value>) {
    settle(core);
    while heard.try_recv().is_ok() {}
}

/// Returns once the config watcher has settled, on its own barriers and no
/// clock: every event its backends had before the call handed over
/// (`ConfigWatcher::drain`) and every pass asked for run, again until a round
/// made no FSEvents watch and handed the watcher no event. A watch made
/// reports through the file it makes (`Probe`), which comes through it
/// before the next round's barrier, as FSEvents hands a watch's events over
/// in order: so the pass its report asks for has run. A change the watcher
/// itself made during a round (an owed off written in place, whose own event
/// comes after that round's barrier) is handed over by the next. A change
/// made before the call has been seen, and applied where it applies. A watch
/// that never reported would hold the barrier, not let the test pass.
fn settle(core: &crate::app::Core) {
    loop {
        let (made, seen, idle) = {
            let mut slot = core.state.watcher.lock();
            let watcher = slot.as_mut().unwrap();
            let (made, seen) = (watcher.watches_made(), watcher.events_seen());
            watcher.drain();
            (made, seen, watcher.when_idle())
        };
        idle();
        let slot = core.state.watcher.lock();
        let watcher = slot.as_ref().unwrap();
        if watcher.watches_made() == made && watcher.events_seen() == seen {
            return;
        }
    }
}

/// Makes `root`'s folders writable again (`make_writable`), and takes their
/// files' and folders' locks off (macOS `chflags -R nouchg`, Linux
/// `chattr -R -i`), when dropped: also as a test that failed unwinds, so its temporary folder can
/// be removed.
struct WritableOnDrop(std::path::PathBuf);

impl Drop for WritableOnDrop {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("chflags")
            .arg("-R")
            .arg("nouchg")
            .arg(&self.0)
            .status();
        // Only a run that could make a folder immutable can take it off.
        #[cfg(target_os = "linux")]
        let _ = std::process::Command::new("chattr")
            .arg("-R")
            .arg("-i")
            .arg(&self.0)
            .stderr(std::process::Stdio::null())
            .status();
        make_writable(&self.0);
    }
}

/// The steps of the config watcher's follower (`config::FOLLOWING`) from now
/// on: `step` sees each, on whichever thread takes it.
fn on_following(step: impl Fn(&crate::config::Following) + Send + Sync + 'static) {
    *crate::config::FOLLOWING.lock() = Some(Arc::new(step));
}

/// Repoints the link `link` to `target` in one rename, as `ln -sfn` does.
fn repoint(link: &std::path::Path, target: impl AsRef<std::path::Path>) {
    let next = link.with_file_name(".repointing");
    std::os::unix::fs::symlink(target, &next).unwrap();
    fs_err::rename(&next, link).unwrap();
}

/// A settings folder link repointed to a folder not made yet: the watcher
/// watches for its making where the link is, and once the folder and its
/// settings are made, after the watcher has settled on the link leading to
/// nothing, they apply, and later changes there are noticed.
#[test]
fn the_config_watcher_follows_a_settings_folder_link_into_a_folder_made_later() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    if config_subprocess(
        "the_config_watcher_follows_a_settings_folder_link_into_a_folder_made_later",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    fs_err::create_dir_all(base.join("first")).unwrap();
    fs_err::write(base.join("first/config.toml"), font_size(12.0)).unwrap();
    std::os::unix::fs::symlink("first", &settings).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    repoint(&settings, "later");
    // The settings apply as they are with no folder (the defaults) once the
    // watcher has followed the link to nothing: only then is it made.
    broadcast_with_font_size(&core, &heard, 11.0, "the settings with no folder");
    fs_err::create_dir_all(base.join("later")).unwrap();
    save_by_rename(&base.join("later/config.toml"), &font_size(14.0));
    broadcast_with_font_size(&core, &heard, 14.0, "the settings in the folder made later");
    save_by_rename(&settings.join("config.toml"), &font_size(15.0));
    broadcast_with_font_size(
        &core,
        &heard,
        15.0,
        "a later change in the folder made later",
    );
    core.state.watcher.lock().take();
}

/// A settings file that is a link into folders not made yet: the watcher
/// watches for each folder's making from the nearest one there, and once
/// they and the file are made, its settings apply, and later edits through
/// the link are noticed.
#[test]
fn the_config_watcher_follows_a_linked_settings_file_into_folders_made_later() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_follows_a_linked_settings_file_into_folders_made_later",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let inner = settings.parent().unwrap().join("later/inner");
    let config = settings.join("config.toml");
    std::os::unix::fs::symlink(inner.join("config.toml"), &config).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    fs_err::create_dir_all(&inner).unwrap();
    save_by_rename(&inner.join("config.toml"), &font_size(14.0));
    broadcast_with_font_size(&core, &heard, 14.0, "the linked file made later");
    fs_err::write(&config, font_size(15.0)).unwrap();
    broadcast_with_font_size(&core, &heard, 15.0, "a later edit through the link");
    core.state.watcher.lock().take();
}

/// A folder a pass of following is to watch is gone when the pass asks for
/// it, and back before the pass resolves the settings again: the watch it
/// could not make does not count, so another pass makes it, and a change
/// there is noticed.
#[test]
fn the_config_watcher_asks_again_for_a_folder_gone_when_it_was_to_watch_it() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    if config_subprocess(
        "the_config_watcher_asks_again_for_a_folder_gone_when_it_was_to_watch_it",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    for (folder, size) in [("first", 12.0), ("second", 13.0)] {
        fs_err::create_dir_all(base.join(folder)).unwrap();
        fs_err::write(base.join(folder).join("config.toml"), font_size(size)).unwrap();
    }
    std::os::unix::fs::symlink("first", &settings).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    // The first pass's folder is away while it asks for it.
    let (second, away) = (base.join("second"), base.join("away"));
    let moved = std::sync::atomic::AtomicBool::new(false);
    let (ended, passes) = mpsc::channel();
    on_following(move |step| match step {
        crate::config::Following::Resolved if !moved.load(Ordering::SeqCst) => {
            fs_err::rename(&second, &away).unwrap();
        }
        crate::config::Following::Installed if !moved.load(Ordering::SeqCst) => {
            fs_err::rename(&away, &second).unwrap();
            moved.store(true, Ordering::SeqCst);
        }
        crate::config::Following::Ended {
            folders, settled, ..
        } => {
            let _ = ended.send((folders.clone(), *settled));
        }
        _ => {}
    });
    repoint(&settings, "second");
    let (_, settled) = passes.recv_timeout(STEP).expect("the first pass ended");
    assert!(
        !settled,
        "the watch the first pass could not make counted as made"
    );
    let second = fs_err::canonicalize(base.join("second")).unwrap();
    settle(&core);
    assert!(
        passes.try_iter().any(
            |(folders, settled)| settled && folders.iter().any(|(folder, _)| *folder == second)
        ),
        "a later pass watches the folder"
    );
    broadcast_with_font_size(&core, &heard, 13.0, "the repointed link's settings");
    save_by_rename(&settings.join("config.toml"), &font_size(15.0));
    broadcast_with_font_size(&core, &heard, 15.0, "a change in the folder that was away");
    core.state.watcher.lock().take();
}

/// A settings file reaches its file through a link outside the settings
/// folder, which is repointed, and moved back while the pass that follows it
/// has resolved where it led and not yet watched there. The move back's own
/// event is matched against the folders watched before, where it led then,
/// so it starts no pass: the pass sees it by resolving the settings again
/// once it watches, and another pass watches where the link leads now.
#[test]
fn the_config_watcher_follows_a_link_moved_while_a_pass_followed_it() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_follows_a_link_moved_while_a_pass_followed_it",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    for (folder, size) in [("first", 12.0), ("second", 13.0)] {
        fs_err::create_dir_all(base.join(folder)).unwrap();
        fs_err::write(base.join(folder).join("config.toml"), font_size(size)).unwrap();
    }
    fs_err::create_dir_all(base.join("links")).unwrap();
    let hop = base.join("links/hop.toml");
    std::os::unix::fs::symlink(base.join("first/config.toml"), &hop).unwrap();
    std::os::unix::fs::symlink(&hop, settings.join("config.toml")).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let (ended, passes) = mpsc::channel();
    let (back, first) = (hop.clone(), base.join("first/config.toml"));
    let moved = std::sync::atomic::AtomicBool::new(false);
    on_following(move |step| match step {
        crate::config::Following::Resolved if !moved.swap(true, Ordering::SeqCst) => {
            repoint(&back, &first);
        }
        crate::config::Following::Ended {
            folders, settled, ..
        } => {
            let _ = ended.send((folders.clone(), *settled));
        }
        _ => {}
    });
    repoint(&hop, base.join("second/config.toml"));
    settle(&core);
    let watched = passes
        .try_iter()
        .filter_map(|(folders, settled)| settled.then_some(folders))
        .last()
        .expect("no pass of following settled");
    let resolved = fs_err::canonicalize(&base).unwrap();
    let watches = |folder: &str| watched.iter().any(|(at, _)| *at == resolved.join(folder));
    assert!(
        watches("first") && !watches("second"),
        "the settled pass watches where the link leads now: {watched:?}"
    );
    save_by_rename(&base.join("first/config.toml"), &font_size(17.0));
    broadcast_with_font_size(&core, &heard, 17.0, "an edit where the link leads now");
    core.state.watcher.lock().take();
}

/// A link a settings file reaches its file through, repointed several times
/// in quick succession: the watcher ends up watching where it leads last,
/// and a change there is noticed.
#[test]
fn the_config_watcher_follows_a_link_repointed_many_times_to_where_it_leads_last() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_follows_a_link_repointed_many_times_to_where_it_leads_last",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    for (folder, size) in [("first", 12.0), ("second", 13.0), ("third", 14.0)] {
        fs_err::create_dir_all(base.join(folder)).unwrap();
        fs_err::write(base.join(folder).join("config.toml"), font_size(size)).unwrap();
    }
    fs_err::create_dir_all(base.join("links")).unwrap();
    let hop = base.join("links/hop.toml");
    std::os::unix::fs::symlink(base.join("first/config.toml"), &hop).unwrap();
    std::os::unix::fs::symlink(&hop, settings.join("config.toml")).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    // Only the last leads to the third folder, whose settings only it shows.
    for folder in ["second", "first", "second", "first", "second", "third"] {
        repoint(&hop, base.join(folder).join("config.toml"));
    }
    broadcast_with_font_size(&core, &heard, 14.0, "where the link leads last");
    save_by_rename(&base.join("third/config.toml"), &font_size(18.0));
    broadcast_with_font_size(&core, &heard, 18.0, "a change where the link leads last");
    core.state.watcher.lock().take();
}

/// On macOS's file system, which ignores case, a link can name its file in
/// another spelling than the file's own, and the system reports a change to
/// the file under its own: the watcher records each file there is in the
/// spelling its folder lists, so the change is noticed. A settings file
/// spelled otherwise than River Pilot names it is matched the same way.
#[cfg(target_os = "macos")]
#[test]
fn the_config_watcher_matches_a_file_by_its_own_spelling() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_matches_a_file_by_its_own_spelling",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let dotfiles = settings.parent().unwrap().join("dotfiles");
    fs_err::create_dir_all(&dotfiles).unwrap();
    fs_err::write(dotfiles.join("Actual.toml"), font_size(12.0)).unwrap();
    std::os::unix::fs::symlink("../dotfiles/actual.toml", settings.join("config.toml")).unwrap();
    fs_err::write(settings.join("Chat.toml"), "").unwrap();
    assert!(
        settings.join("config.toml").exists(),
        "the file system ignores case"
    );
    let watched = crate::config::WatchedSettings::beside(&settings.join("config.toml"));
    let changed = |path: std::path::PathBuf| {
        watched.matches(
            &notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Data(
                notify::event::DataChange::Any,
            )))
            .add_path(path),
        )
    };
    let resolved = fs_err::canonicalize(settings.parent().unwrap()).unwrap();
    assert!(
        changed(resolved.join("dotfiles/Actual.toml")),
        "the linked file, as listed"
    );
    assert!(
        changed(resolved.join("settings/Chat.toml")),
        "a settings file, as listed"
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    fs_err::write(dotfiles.join("Actual.toml"), font_size(14.0)).unwrap();
    broadcast_with_font_size(
        &core,
        &heard,
        14.0,
        "an edit of the file a link spells otherwise",
    );
    core.state.watcher.lock().take();
}

/// A settings folder link's folder renamed away, and made again under its
/// name with its settings: the watcher sees the folder go and come back
/// where it was, and the settings in the new folder apply, and a later change
/// there is noticed.
#[test]
fn the_config_watcher_watches_a_linked_folder_made_again_after_it_was_renamed_away() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    if config_subprocess(
        "the_config_watcher_watches_a_linked_folder_made_again_after_it_was_renamed_away",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    fs_err::create_dir_all(base.join("target")).unwrap();
    fs_err::write(base.join("target/config.toml"), font_size(12.0)).unwrap();
    std::os::unix::fs::symlink("target", &settings).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    fs_err::rename(base.join("target"), base.join("away")).unwrap();
    fs_err::create_dir_all(base.join("target")).unwrap();
    save_by_rename(&base.join("target/config.toml"), &font_size(14.0));
    broadcast_with_font_size(&core, &heard, 14.0, "the settings in the folder made again");
    save_by_rename(&settings.join("config.toml"), &font_size(15.0));
    broadcast_with_font_size(
        &core,
        &heard,
        15.0,
        "a later change in the folder made again",
    );
    core.state.watcher.lock().take();
}

/// A folder the settings lead to replaced by another under the same name,
/// before the watcher reconciles with the change: the watch is of the folder
/// it was made for (its device and inode), not of a name, so the new folder
/// is watched, and a change there is noticed.
#[test]
fn the_config_watcher_watches_a_folder_replaced_under_the_same_name() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    if config_subprocess(
        "the_config_watcher_watches_a_folder_replaced_under_the_same_name",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    fs_err::create_dir_all(base.join("target")).unwrap();
    fs_err::write(base.join("target/config.toml"), font_size(12.0)).unwrap();
    std::os::unix::fs::symlink("target", &settings).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    // The new folder is in place before the first pass resolves anything.
    let target = base.join("target");
    let replaced = std::sync::atomic::AtomicBool::new(false);
    let (made, new) = mpsc::channel();
    let (ended, passes) = mpsc::channel();
    on_following(move |step| match step {
        crate::config::Following::Asking if !replaced.swap(true, Ordering::SeqCst) => {
            use std::os::unix::fs::MetadataExt;
            fs_err::create_dir_all(&target).unwrap();
            fs_err::write(target.join("config.toml"), font_size(14.0)).unwrap();
            let made_now = fs_err::metadata(&target).unwrap();
            let _ = made.send((made_now.dev(), made_now.ino()));
        }
        crate::config::Following::Ended {
            folders, settled, ..
        } => {
            let _ = ended.send((folders.clone(), *settled));
        }
        _ => {}
    });
    fs_err::rename(base.join("target"), base.join("away")).unwrap();
    let new = new.recv_timeout(STEP).expect("the folder was replaced");
    // The watcher settles watching the new folder, by what it is.
    let target = fs_err::canonicalize(base.join("target")).unwrap();
    settle(&core);
    assert!(
        passes
            .try_iter()
            .any(|(folders, settled)| settled && folders.contains(&(target.clone(), new))),
        "the watcher settled watching the folder now there"
    );
    broadcast_with_font_size(&core, &heard, 14.0, "the settings in the folder now there");
    save_by_rename(&settings.join("config.toml"), &font_size(15.0));
    broadcast_with_font_size(&core, &heard, 15.0, "a change in the folder now there");
    core.state.watcher.lock().take();
}

/// A settings folder link replaced by a folder of settings, which then is
/// renamed away, and the link put back: the watcher follows each, the
/// folder's settings applying and then the link's again, and a change
/// through the link is noticed.
#[test]
fn the_config_watcher_follows_a_settings_link_replaced_by_a_folder_and_put_back() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    if config_subprocess(
        "the_config_watcher_follows_a_settings_link_replaced_by_a_folder_and_put_back",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    for (folder, size) in [("target", 12.0), ("folder", 13.0)] {
        fs_err::create_dir_all(base.join(folder)).unwrap();
        fs_err::write(base.join(folder).join("config.toml"), font_size(size)).unwrap();
    }
    std::os::unix::fs::symlink("target", &settings).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    fs_err::remove_file(&settings).unwrap();
    fs_err::rename(base.join("folder"), &settings).unwrap();
    broadcast_with_font_size(&core, &heard, 13.0, "the folder that replaced the link");
    fs_err::write(base.join("target/config.toml"), font_size(14.0)).unwrap();
    fs_err::rename(&settings, base.join("away")).unwrap();
    std::os::unix::fs::symlink("target", &settings).unwrap();
    broadcast_with_font_size(&core, &heard, 14.0, "the link put back");
    fs_err::write(settings.join("config.toml"), font_size(15.0)).unwrap();
    broadcast_with_font_size(&core, &heard, 15.0, "a change through the link put back");
    core.state.watcher.lock().take();
}

/// A settings folder replaced by a link to another folder, and back: the
/// watcher follows each, and a change in either is noticed.
#[test]
fn the_config_watcher_follows_a_settings_folder_replaced_by_a_link_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_follows_a_settings_folder_replaced_by_a_link_and_back",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    fs_err::create_dir_all(base.join("target")).unwrap();
    fs_err::write(base.join("target/config.toml"), font_size(13.0)).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    fs_err::rename(&settings, base.join("away")).unwrap();
    std::os::unix::fs::symlink("target", &settings).unwrap();
    broadcast_with_font_size(&core, &heard, 13.0, "the link that replaced the folder");
    fs_err::write(settings.join("config.toml"), font_size(14.0)).unwrap();
    broadcast_with_font_size(&core, &heard, 14.0, "a change through the link");
    fs_err::write(base.join("away/config.toml"), font_size(16.0)).unwrap();
    fs_err::remove_file(&settings).unwrap();
    fs_err::rename(base.join("away"), &settings).unwrap();
    broadcast_with_font_size(&core, &heard, 16.0, "the folder put back");
    save_by_rename(&settings.join("config.toml"), &font_size(17.0));
    broadcast_with_font_size(&core, &heard, 17.0, "a change in the folder put back");
    core.state.watcher.lock().take();
}

/// The folder the settings folder is in, renamed away, and made again with
/// a settings folder of its own: the watcher sees the folder above go (its
/// own watch shows it), watches for its making from the folder that is
/// there, and the new settings apply, and a later change is noticed.
#[test]
fn the_config_watcher_follows_the_folder_above_the_settings_renamed_away() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("above/settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_follows_the_folder_above_the_settings_renamed_away",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let above = settings.parent().unwrap().to_path_buf();
    let base = above.parent().unwrap().to_path_buf();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    fs_err::rename(&above, base.join("away")).unwrap();
    // Seen from the renamed folder's own watch alone: nothing above it is
    // watched, and on macOS nothing there names its settings folder again.
    broadcast_with_font_size(
        &core,
        &heard,
        11.0,
        "the settings with their folder renamed away",
    );
    fs_err::create_dir_all(&settings).unwrap();
    save_by_rename(&settings.join("config.toml"), &font_size(14.0));
    broadcast_with_font_size(&core, &heard, 14.0, "the settings folder made again");
    save_by_rename(&settings.join("config.toml"), &font_size(15.0));
    broadcast_with_font_size(&core, &heard, 15.0, "a later change there");
    core.state.watcher.lock().take();
}

/// A link a settings file reaches its file through, repointed 96 times
/// while the follower's first pass is held: every change asks the one
/// follower for a pass, no thread of its own each, and the follower settles
/// on where the link leads last, where a change is noticed. Dropping the
/// watcher ends the follower.
#[test]
fn the_config_watcher_has_one_follower_however_many_changes_it_sees() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_has_one_follower_however_many_changes_it_sees",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    for (folder, size) in [("first", 12.0), ("second", 13.0), ("third", 14.0)] {
        fs_err::create_dir_all(base.join(folder)).unwrap();
        fs_err::write(base.join(folder).join("config.toml"), font_size(size)).unwrap();
    }
    fs_err::create_dir_all(base.join("links")).unwrap();
    let hop = base.join("links/hop.toml");
    std::os::unix::fs::symlink(base.join("first/config.toml"), &hop).unwrap();
    std::os::unix::fs::symlink(&hop, settings.join("config.toml")).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    // Threads the follower runs on, from now on: those alive, and the most.
    let threads = Arc::new((AtomicUsize::new(0), AtomicUsize::new(0)));
    let (held, holding) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let released = parking_lot::Mutex::new(released);
    let (asked, requests) = mpsc::channel();
    let (ended, passes) = mpsc::channel();
    let (exited, exits) = mpsc::channel();
    let holds = std::sync::atomic::AtomicBool::new(true);
    let counted = threads.clone();
    on_following(move |step| match step {
        crate::config::Following::Spawning => {
            let alive = counted.0.fetch_add(1, Ordering::SeqCst) + 1;
            counted.1.fetch_max(alive, Ordering::SeqCst);
        }
        crate::config::Following::Exiting => {
            counted.0.fetch_sub(1, Ordering::SeqCst);
            let _ = exited.send(());
        }
        crate::config::Following::Asked => {
            let _ = asked.send(());
        }
        crate::config::Following::Resolved if holds.swap(false, Ordering::SeqCst) => {
            let _ = held.send(());
            let _ = released.lock().recv();
        }
        crate::config::Following::Ended {
            folders, settled, ..
        } => {
            let _ = ended.send((folders.clone(), *settled));
        }
        _ => {}
    });
    repoint(&hop, base.join("second/config.toml"));
    holding.recv_timeout(STEP).expect("the first pass is held");
    while requests.try_recv().is_ok() {}
    for change in 0..96 {
        let folder = if change == 95 {
            "third"
        } else if change % 2 == 0 {
            "first"
        } else {
            "second"
        };
        repoint(&hop, base.join(folder).join("config.toml"));
    }
    // A change seen while the pass is held asks for another.
    requests
        .recv_timeout(STEP)
        .expect("a change asked for a pass");
    assert!(
        threads.1.load(Ordering::SeqCst) <= 1,
        "a change asked for a pass on a thread of its own"
    );
    release.send(()).unwrap();
    let third = fs_err::canonicalize(base.join("third")).unwrap();
    settle(&core);
    assert!(
        passes.try_iter().any(|(folders, settled)| settled
            && folders.iter().any(|(folder, _)| *folder == third)),
        "the follower settled where the link leads last"
    );
    assert!(
        threads.1.load(Ordering::SeqCst) <= 1,
        "the changes ran passes on threads of their own"
    );
    save_by_rename(&base.join("third/config.toml"), &font_size(18.0));
    broadcast_with_font_size(&core, &heard, 18.0, "a change where the link leads last");
    core.state.watcher.lock().take();
    exits
        .recv_timeout(STEP)
        .expect("the follower ended with the watcher");
}

/// On macOS's file system, which ignores case, a link names a file not made
/// yet, and the file is then made under another spelling than the link's: a
/// file made beside a path not there yet resolves the settings again, which
/// find it under its own spelling, so its settings apply, and a later edit is
/// noticed.
#[cfg(target_os = "macos")]
#[test]
fn the_config_watcher_finds_a_file_made_later_under_its_own_spelling() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_finds_a_file_made_later_under_its_own_spelling",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let dotfiles = settings.parent().unwrap().join("dotfiles");
    fs_err::create_dir_all(&dotfiles).unwrap();
    std::os::unix::fs::symlink("../dotfiles/actual.toml", settings.join("config.toml")).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    fs_err::write(dotfiles.join("Actual.toml"), font_size(14.0)).unwrap();
    assert!(
        settings.join("config.toml").exists(),
        "the file system ignores case"
    );
    broadcast_with_font_size(&core, &heard, 14.0, "the file made under its own spelling");
    fs_err::write(dotfiles.join("Actual.toml"), font_size(15.0)).unwrap();
    broadcast_with_font_size(&core, &heard, 15.0, "a later edit of the file");
    core.state.watcher.lock().take();
}

/// The settings folder moved away and back, as the same folder, before the
/// follower resolves where the settings lead: Linux has dropped its watch
/// with the move, so the watcher does not count it as watched for being the
/// same folder, and watches it again; a later change there is noticed.
#[cfg(target_os = "linux")]
#[test]
fn the_config_watcher_watches_again_a_settings_folder_moved_away_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_watches_again_a_settings_folder_moved_away_and_back",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let (target, away) = (settings.clone(), base.join("away"));
    let restore = away.clone();
    let moved = std::sync::atomic::AtomicBool::new(false);
    let (restored, restoration) = mpsc::channel();
    let (resolved, resolution) = mpsc::channel();
    on_following(move |step| match step {
        // The event handler has seen the folder gone; the same folder is
        // back before the follower resolves where the settings lead.
        crate::config::Following::Asking if !moved.swap(true, Ordering::SeqCst) => {
            fs_err::rename(&restore, &target).unwrap();
            let _ = restored.send(());
        }
        crate::config::Following::Resolved => {
            let _ = resolved.send(());
        }
        _ => {}
    });
    fs_err::rename(&settings, &away).unwrap();
    restoration
        .recv_timeout(STEP)
        .expect("the folder was put back");
    resolution
        .recv_timeout(STEP)
        .expect("the follower resolved");
    // Notify has handled the moves, and removed the watches they end, and
    // the follower has run the passes they asked for.
    quiet(&core, &heard);
    save_by_rename(&settings.join("config.toml"), &font_size(19.0));
    broadcast_with_font_size(
        &core,
        &heard,
        19.0,
        "an edit after the same folder was put back",
    );
    core.state.watcher.lock().take();
}

/// A folder replaced after notify's backend watched it and before the
/// watcher read what it is: what the watch holds is unknown, so it is not
/// counted, and the folder is watched again. The replacement's settings
/// apply, and a later change there is noticed. (Linux's watch holds the
/// folder it was made on; FSEvents', on macOS, its path.)
#[test]
fn the_config_watcher_counts_a_watch_only_for_the_folder_it_holds() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    if config_subprocess(
        "the_config_watcher_counts_a_watch_only_for_the_folder_it_holds",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    for (name, size) in [("first", 12.0), ("second", 13.0)] {
        fs_err::create_dir_all(base.join(name)).unwrap();
        fs_err::write(base.join(name).join("config.toml"), font_size(size)).unwrap();
    }
    std::os::unix::fs::symlink("first", &settings).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let second = fs_err::canonicalize(base.join("second")).unwrap();
    let replaced = std::sync::atomic::AtomicBool::new(false);
    let (finished, passes) = mpsc::channel();
    let (away, target) = (base.join("away"), second.clone());
    on_following(move |step| match step {
        crate::config::Following::Added(folder)
            if *folder == target && !replaced.swap(true, Ordering::SeqCst) =>
        {
            fs_err::rename(&target, &away).unwrap();
            fs_err::create_dir_all(&target).unwrap();
            fs_err::write(target.join("config.toml"), font_size(14.0)).unwrap();
        }
        crate::config::Following::Ended { settled, .. } => {
            let _ = finished.send(*settled);
        }
        _ => {}
    });
    repoint(&settings, "second");
    settle(&core);
    assert!(
        passes.try_iter().any(|settled| settled),
        "the follower settled"
    );
    broadcast_with_font_size(
        &core,
        &heard,
        14.0,
        "the folder that replaced the one watched",
    );
    quiet(&core, &heard);
    save_by_rename(&settings.join("config.toml"), &font_size(19.0));
    broadcast_with_font_size(&core, &heard, 19.0, "a later edit in the folder watched");
    core.state.watcher.lock().take();
}

/// Folders replaced from a folder above them that the watcher does not
/// watch, after notify's backend watched one and before the watcher read
/// what it is: no event names any folder it watches, so only what each
/// folder is tells them apart. The folder whose watch holds the old one is
/// not counted, every folder replaced is watched again, and the settings
/// there apply; a later change, and a link repointed there, are noticed.
#[test]
fn the_config_watcher_watches_again_folders_replaced_from_above_while_it_watched_them() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("top/g/base/settings");
    if config_subprocess(
        "the_config_watcher_watches_again_folders_replaced_from_above_while_it_watched_them",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    let top = base.parent().unwrap().parent().unwrap().to_path_buf();
    // The folders of the settings, and the link to the first of them.
    let make = {
        let (base, settings) = (base.clone(), settings.clone());
        move |sizes: [(&str, f64); 2], to: &str| {
            for (name, size) in sizes {
                fs_err::create_dir_all(base.join(name)).unwrap();
                fs_err::write(base.join(name).join("config.toml"), font_size(size)).unwrap();
            }
            std::os::unix::fs::symlink(to, &settings).unwrap();
        }
    };
    make([("first", 12.0), ("second", 13.0)], "first");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let second = fs_err::canonicalize(base.join("second")).unwrap();
    let replaced = std::sync::atomic::AtomicBool::new(false);
    let away = top.with_file_name("away");
    on_following(move |step| {
        if let crate::config::Following::Added(folder) = step
            && *folder == second
            && !replaced.swap(true, Ordering::SeqCst)
        {
            fs_err::rename(&top, &away).unwrap();
            make([("first", 16.0), ("second", 14.0)], "second");
        }
    });
    repoint(&settings, "second");
    broadcast_with_font_size(&core, &heard, 14.0, "the folders made again from above");
    quiet(&core, &heard);
    save_by_rename(&settings.join("config.toml"), &font_size(19.0));
    broadcast_with_font_size(
        &core,
        &heard,
        19.0,
        "a change in the settings folder made again",
    );
    quiet(&core, &heard);
    repoint(&settings, "first");
    broadcast_with_font_size(
        &core,
        &heard,
        16.0,
        "the link repointed in the folder made again",
    );
    core.state.watcher.lock().take();
}

/// Waits until the config watcher has settled (`settle`), on its own
/// barriers and no clock, and checks that `done` holds then: after the
/// passes of the follower the change asked for (`Following::Passed`, sent on
/// `passed`, which are let go), or none where it held already.
#[cfg(target_os = "macos")]
fn passes_until(
    core: &crate::app::Core,
    passed: &mpsc::Receiver<()>,
    done: impl Fn() -> bool,
    what: &str,
) {
    settle(core);
    while passed.try_recv().is_ok() {}
    assert!(done(), "no pass for {what}");
}

/// Two settings files reach their files through links in a folder watched
/// for names only, and the links trade where they lead: no path or folder
/// watched changes, but which file each setting is read from does, so the
/// change is followed, and the settings apply as the files now say.
#[test]
fn the_config_watcher_notices_settings_links_trading_their_files() {
    use notify::event::{EventKind, ModifyKind, RenameMode};
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    if config_subprocess(
        "the_config_watcher_notices_settings_links_trading_their_files",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap();
    let links = base.join("links");
    let values = base.join("values");
    for folder in [&settings, &links, &values] {
        fs_err::create_dir_all(folder).unwrap();
    }
    let path = settings.join("config.toml");
    fs_err::write(&path, "").unwrap();
    fs_err::write(values.join("on.toml"), "enabled = true\n").unwrap();
    fs_err::write(values.join("off.toml"), "enabled = false\n").unwrap();
    symlink("../links/send", settings.join("send-after-turn.toml")).unwrap();
    symlink("../links/shared", settings.join("shared-daemon.toml")).unwrap();
    symlink("../values/on.toml", links.join("send")).unwrap();
    symlink("../values/off.toml", links.join("shared")).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let (_root, core) = crate::session_tests::core().unwrap();
    *core.state.config.lock() = crate::config::load(&path).unwrap();
    let watched = crate::config::WatchedSettings::beside(&path);
    assert!(core.state.config.lock().send_after_turn.enabled);
    assert!(!core.state.config.lock().shared_daemon.enabled);
    repoint(&links.join("send"), "../values/off.toml");
    repoint(&links.join("shared"), "../values/on.toml");
    // As kqueue reports an entry changed in the links' folder, unnamed.
    let names = notify::Event::new(EventKind::Modify(ModifyKind::Any))
        .add_path(fs_err::canonicalize(&links).unwrap());
    assert_eq!(
        watched.handle(&core, &names),
        crate::config::Handled::Moved,
        "links trading their files went unnoticed"
    );
    // Once the follower has moved to where they lead, a change there
    // reloads them as the files now say.
    let now = crate::config::WatchedSettings::beside(&path);
    let renamed = notify::Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Any)))
        .add_path(fs_err::canonicalize(&links).unwrap().join("send"));
    assert_eq!(
        now.handle(&core, &renamed),
        crate::config::Handled::Reloaded
    );
    assert!(!core.state.config.lock().send_after_turn.enabled);
    assert!(core.state.config.lock().shared_daemon.enabled);
}

/// A backend that fails to start, after the follower has: the follower is
/// stopped, its thread ends, and the core it held is let go. The process
/// has no descriptor to spare, so the backend's own start fails.
#[test]
fn the_config_watcher_stops_its_follower_when_a_backend_fails_to_start() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_stops_its_follower_when_a_backend_fails_to_start",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let (_root, core) = crate::session_tests::core().unwrap();
    let held = Arc::strong_count(&core.state);
    let (started, start) = mpsc::channel();
    let (exited, exit) = mpsc::channel();
    on_following(move |step| match step {
        crate::config::Following::Spawning => {
            let _ = started.send(());
        }
        crate::config::Following::Exiting => {
            let _ = exited.send(());
        }
        _ => {}
    });
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: plain libc calls on values of our own, on this test's own
    // process; the limit is put back before anything is asserted.
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) },
        0
    );
    let none = libc::rlimit {
        rlim_cur: 0,
        rlim_max: limit.rlim_max,
    };
    // SAFETY: as above.
    assert_eq!(
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const none) },
        0
    );
    let watched = crate::config::watch(&core);
    // SAFETY: puts back what `getrlimit` found.
    assert_eq!(
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) },
        0
    );
    assert!(watched.is_err(), "a backend started without a descriptor");
    start
        .recv_timeout(STEP)
        .expect("the follower started first");
    assert!(core.state.watcher.lock().is_none());
    exit.recv_timeout(STEP)
        .expect("the follower was left running");
    assert_eq!(
        Arc::strong_count(&core.state),
        held,
        "the follower's core was kept"
    );
}

/// A folder above the settings that the watcher does not watch, swapped
/// for another while a folder below is watched and swapped back before the
/// watcher reads it: both reads by path name the first folder, but the
/// watch holds the one below the other. The watcher records what the watch
/// holds, finds it is not where the settings lead, and watches again; a
/// later change is noticed.
#[test]
fn the_config_watcher_counts_the_folder_a_watch_holds_through_a_swap_above_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("top/g/base/settings");
    if config_subprocess(
        "the_config_watcher_counts_the_folder_a_watch_holds_through_a_swap_above_and_back",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    let top = base.parent().unwrap().parent().unwrap().to_path_buf();
    let other = top.with_file_name("other");
    let away = top.with_file_name("away");
    for tree in [&top, &other] {
        for (name, size) in [("first", 12.0), ("second", 13.0)] {
            fs_err::create_dir_all(tree.join("g/base").join(name)).unwrap();
            fs_err::write(
                tree.join("g/base").join(name).join("config.toml"),
                font_size(size),
            )
            .unwrap();
        }
        std::os::unix::fs::symlink("first", tree.join("g/base/settings")).unwrap();
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let second = fs_err::canonicalize(base.join("second")).unwrap();
    let swapped = std::sync::atomic::AtomicBool::new(false);
    let back = std::sync::atomic::AtomicBool::new(false);
    on_following(move |step| match step {
        crate::config::Following::BeforeAdd(folder)
            if *folder == second && !swapped.swap(true, Ordering::SeqCst) =>
        {
            fs_err::rename(&top, &away).unwrap();
            fs_err::rename(&other, &top).unwrap();
        }
        crate::config::Following::Added(folder)
            if *folder == second && !back.swap(true, Ordering::SeqCst) =>
        {
            fs_err::rename(&top, &other).unwrap();
            fs_err::rename(&away, &top).unwrap();
        }
        _ => {}
    });
    repoint(&settings, "second");
    broadcast_with_font_size(&core, &heard, 13.0, "the settings where the link leads");
    quiet(&core, &heard);
    save_by_rename(&settings.join("config.toml"), &font_size(19.0));
    broadcast_with_font_size(
        &core,
        &heard,
        19.0,
        "a change in the folder the settings lead to",
    );
    core.state.watcher.lock().take();
}

/// A folder the settings lead through, moved away and back while the
/// watcher watches folders below it: they are still the folders watched,
/// and a later change below is noticed.
#[test]
fn the_config_watcher_still_watches_folders_below_one_moved_away_and_back() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("base/settings");
    if config_subprocess(
        "the_config_watcher_still_watches_folders_below_one_moved_away_and_back",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    let target = base.join("target");
    fs_err::create_dir_all(target.join("river-pilot")).unwrap();
    fs_err::write(target.join("river-pilot/config.toml"), font_size(12.0)).unwrap();
    std::os::unix::fs::symlink("target/river-pilot", &settings).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let away = base.join("away");
    let (restore, back) = (away.clone(), target.clone());
    let moved = std::sync::atomic::AtomicBool::new(false);
    let (restored, restoration) = mpsc::channel();
    on_following(move |step| {
        if let crate::config::Following::Asking = step
            && !moved.swap(true, Ordering::SeqCst)
        {
            fs_err::rename(&restore, &back).unwrap();
            let _ = restored.send(());
        }
    });
    fs_err::rename(&target, &away).unwrap();
    restoration
        .recv_timeout(STEP)
        .expect("the folder was put back");
    quiet(&core, &heard);
    save_by_rename(&settings.join("config.toml"), &font_size(19.0));
    broadcast_with_font_size(&core, &heard, 19.0, "a change below the folder put back");
    core.state.watcher.lock().take();
}

/// Events the system dropped (`Rescan`) leave every watch unknown: a watch
/// the backend lost unseen is made again, the settings are reloaded, and a
/// later change there is noticed.
#[test]
fn the_config_watcher_watches_everything_again_after_events_are_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_watches_everything_again_after_events_are_dropped",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let folder = fs_err::canonicalize(&settings).unwrap();
    core.state
        .watcher
        .lock()
        .as_mut()
        .unwrap()
        .lose_watch(&folder);
    let (ended, passes) = mpsc::channel();
    on_following(move |step| {
        if let crate::config::Following::Ended { settled: true, .. } = step {
            let _ = ended.send(());
        }
    });
    let dropped =
        notify::Event::new(notify::EventKind::Other).set_flag(notify::event::Flag::Rescan);
    core.state
        .watcher
        .lock()
        .as_ref()
        .unwrap()
        .deliver(&core, &dropped);
    passes
        .recv_timeout(STEP)
        .expect("no pass watched everything again");
    broadcast_with_font_size(
        &core,
        &heard,
        12.0,
        "the settings reloaded after events were dropped",
    );
    quiet(&core, &heard);
    save_by_rename(&settings.join("config.toml"), &font_size(19.0));
    broadcast_with_font_size(&core, &heard, 19.0, "a change in the folder watched again");
    core.state.watcher.lock().take();
}

/// inotify's queue overflowing while the watcher's thread is held in a
/// reload: the settings folder replaced meanwhile goes unreported, and the
/// overflow (`Rescan`) has every watch made again; a later change in the
/// new folder is noticed.
#[cfg(target_os = "linux")]
#[test]
fn the_config_watcher_watches_everything_again_after_inotify_s_queue_overflows() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_watches_everything_again_after_inotify_s_queue_overflows",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    for name in ["noise-a", "noise-b"] {
        fs_err::write(settings.join(name), "noise").unwrap();
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let (entered, entry) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    *crate::config::RELOAD_READ.lock() = Some(Box::new(move || {
        let _ = entered.send(());
        let _ = released.recv();
    }));
    // One write in place: one change to the config file, whose reload holds
    // the watcher's thread.
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(settings.join("config.toml"))
            .unwrap();
        file.write_all(font_size(13.0).as_bytes()).unwrap();
    }
    entry
        .recv_timeout(STEP)
        .expect("the watcher's thread is held in its reload");
    let capacity: usize = fs_err::read_to_string("/proc/sys/fs/inotify/max_queued_events")
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Two files in turn, so inotify merges none of the changes.
    for change in 0..=capacity {
        let name = if change % 2 == 0 {
            "noise-a"
        } else {
            "noise-b"
        };
        fs_err::set_permissions(settings.join(name), std::fs::Permissions::from_mode(0o600))
            .unwrap();
    }
    fs_err::rename(&settings, settings.with_file_name("away")).unwrap();
    fs_err::create_dir_all(&settings).unwrap();
    fs_err::write(settings.join("config.toml"), font_size(14.0)).unwrap();
    release.send(()).unwrap();
    quiet(&core, &heard);
    save_by_rename(&settings.join("config.toml"), &font_size(19.0));
    broadcast_with_font_size(&core, &heard, 19.0, "a change after inotify dropped events");
    core.state.watcher.lock().take();
}

/// Swaps two folders by name.
fn swap_folders(a: &std::path::Path, b: &std::path::Path) {
    let between = a.with_file_name(".swapping");
    fs_err::rename(a, &between).unwrap();
    fs_err::rename(b, a).unwrap();
    fs_err::rename(&between, b).unwrap();
}

/// How the sequence test's backend double (`FakeBackend`) holds watches and
/// reports changes: as inotify does on Linux, or as FSEvents and kqueue do
/// on macOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Model {
    /// Every folder through a handle on it, one watch for every path to a
    /// folder (a second path to a folder watched gets its watch), each
    /// reporting its entries by name, what is written in them, and itself
    /// moved, removed or its attributes changed; a folder removed ends its
    /// watch, which it reports.
    Inotify,
    /// A folder of settings files by its path (FSEvents), reporting its
    /// entries by name and what is written in them; every other folder
    /// through a descriptor of its own (kqueue), reporting an entry made,
    /// removed or renamed in it as a change to the folder alone, and itself
    /// moved, removed or its attributes changed. A revoked descriptor
    /// reports the folder removed, and nothing after.
    Mac,
}

/// How a watch the double holds reports what it sees (`Model`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sees {
    Inotify,
    Kqueue,
    FsEvents,
}

/// A watch the double's system holds through a handle: what its folder is,
/// and whether it still reports anything.
#[derive(Clone, Copy, Debug)]
struct FakeWatch {
    id: crate::config::FolderId,
    live: bool,
}

/// The failures and changes the double is told to make while the watcher
/// watches a folder.
#[derive(Clone, Debug, Default)]
struct Faults {
    /// Refuse the next watch made through a handle.
    add: bool,
    /// Refuse this folder the next time the watches by path are made.
    made: Option<std::path::PathBuf>,
    /// Swap two folders around the next watch made through a handle, and
    /// swap them back once it is made.
    swap: Option<(std::path::PathBuf, std::path::PathBuf)>,
    /// Make the next folder watched through a handle below the second
    /// folder a link to the first while it is opened, and put it back once
    /// the watch is made.
    alias: Option<(std::path::PathBuf, std::path::PathBuf)>,
}

/// What the double reports, in turn: an event, or a watch the system ended,
/// which the watcher's backend finds as it reads it (`FolderWatch`): it
/// takes every claim on the watch back, then reports each path that claimed
/// it removed (`RemoveKind::Other`).
#[derive(Debug)]
enum Reported {
    Event(notify::Event),
    Ended(u64),
}

/// The sequence test's backend double (`every_short_sequence`), and the file
/// system changes the test makes: each change goes through it, which
/// reports it to every watch that sees it, as its `model`'s system does, as
/// it is made, so a change undone at once still shows, as do those made
/// while the watcher watches a folder. Its watches through a handle are
/// claimed as the watcher's own are (`Claims`).
struct FakeBackend {
    model: Model,
    /// The system's watches through a handle, by key.
    kernel: std::collections::HashMap<u64, FakeWatch>,
    /// The paths claiming each.
    claims: crate::folder_watch::Claims<u64, ()>,
    /// What each path claiming a watch asked for it for.
    kinds: BTreeMap<std::path::PathBuf, crate::config::WatchFor>,
    next: u64,
    /// macOS: the folders asked for by path, those the watch holds, and
    /// whether they changed since it was made.
    roots: std::collections::BTreeSet<std::path::PathBuf>,
    by_path: std::collections::BTreeSet<std::path::PathBuf>,
    changed: bool,
    faults: Faults,
    /// What it reported, not yet handed to the watcher.
    queue: Vec<Reported>,
}

impl crate::config::Backend for FakeBackend {
    fn add(
        &mut self,
        folder: &std::path::Path,
        watch: crate::config::WatchFor,
    ) -> std::io::Result<Option<crate::config::FolderId>> {
        if self.model == Model::Mac && watch == crate::config::WatchFor::Contents {
            self.changed |= self.roots.insert(folder.to_path_buf());
            return Ok(None);
        }
        if std::mem::take(&mut self.faults.add) {
            return Err(std::io::Error::other("the system refused a watch"));
        }
        self.release(folder);
        // Only two folders there can be swapped, and only a folder there
        // made a link.
        let swap = self
            .faults
            .swap
            .take()
            .filter(|(a, b)| a.is_dir() && b.is_dir());
        if let Some((a, b)) = &swap {
            self.swap(a, b);
        }
        let aside = folder.with_file_name(".aliased");
        let alias = self
            .faults
            .alias
            .take()
            .filter(|(target, below)| {
                use std::os::unix::fs::PermissionsExt;
                folder.starts_with(below)
                    && folder != below
                    && target.is_dir()
                    && folder.is_dir()
                    && target != folder
                    && fs_err::metadata(folder.parent().unwrap())
                        .is_ok_and(|parent| parent.permissions().mode() & 0o200 != 0)
            })
            .map(|(target, _)| target);
        if let Some(target) = &alias {
            self.rename(folder, &aside);
            self.symlink(target, folder);
        }
        let id = crate::config::folder_id(folder);
        if alias.is_some() {
            self.remove_entry(folder);
            self.rename(&aside, folder);
        }
        if let Some((a, b)) = &swap {
            self.swap(a, b);
        }
        let id = id.ok_or(std::io::ErrorKind::NotFound)?;
        // inotify gives a folder it watches already the watch it has.
        let shared = (self.model == Model::Inotify)
            .then(|| {
                self.kernel
                    .iter()
                    .find(|(_, watch)| watch.id == id && watch.live)
                    .map(|(key, _)| *key)
            })
            .flatten();
        let key = shared.unwrap_or_else(|| {
            self.next += 1;
            self.kernel.insert(self.next, FakeWatch { id, live: true });
            self.next
        });
        self.claims.claim(folder, key, ());
        self.kinds.insert(folder.to_path_buf(), watch);
        Ok(Some(id))
    }

    fn remove(&mut self, folder: &std::path::Path, watch: crate::config::WatchFor) {
        if self.model == Model::Mac && watch == crate::config::WatchFor::Contents {
            self.changed |= self.roots.remove(folder);
            return;
        }
        self.release(folder);
    }

    fn made(&mut self) -> notify::Result<()> {
        if self.model != Model::Mac || !std::mem::take(&mut self.changed) {
            return Ok(());
        }
        let refused = self.faults.made.take();
        let mut failure = None;
        self.by_path = self
            .roots
            .iter()
            .filter(|root| {
                let taken = root.is_dir() && refused.as_deref() != Some(root.as_path());
                if !taken {
                    failure = Some(notify::Error::path_not_found().add_path((*root).clone()));
                }
                taken
            })
            .cloned()
            .collect();
        let held = self.by_path.clone();
        self.roots.retain(|root| held.contains(root));
        failure.map_or(Ok(()), Err)
    }

    fn holds(&self, folder: &std::path::Path, watch: crate::config::WatchFor) -> bool {
        if self.model == Model::Mac && watch == crate::config::WatchFor::Contents {
            return self.by_path.contains(folder);
        }
        self.claims.key(folder).is_some()
    }
}

impl FakeBackend {
    fn new(model: Model) -> Self {
        Self {
            model,
            kernel: std::collections::HashMap::new(),
            claims: crate::folder_watch::Claims::new(),
            kinds: BTreeMap::new(),
            next: 0,
            roots: std::collections::BTreeSet::new(),
            by_path: std::collections::BTreeSet::new(),
            changed: false,
            faults: Faults::default(),
            queue: Vec::new(),
        }
    }

    /// Takes back `folder`'s claim, giving up its watch with the last claim.
    fn release(&mut self, folder: &std::path::Path) {
        self.kinds.remove(folder);
        if let Some((key, ())) = self.claims.release(folder) {
            self.kernel.remove(&key);
        }
    }

    /// The watches that see `folder` now: through a handle, by what it is;
    /// by path, by its path. Each with the path it reports under.
    fn watchers(&self, folder: &std::path::Path) -> Vec<(std::path::PathBuf, Sees)> {
        let mut found = Vec::new();
        if let Some(id) = crate::config::folder_id(folder) {
            for (key, watch) in &self.kernel {
                if watch.id == id && watch.live {
                    let sees = match self.model {
                        Model::Inotify => Sees::Inotify,
                        Model::Mac => Sees::Kqueue,
                    };
                    found.extend(self.claims.paths(*key).into_iter().map(|path| (path, sees)));
                }
            }
        }
        if let Ok(resolved) = fs_err::canonicalize(folder)
            && self.by_path.contains(&resolved)
        {
            found.push((resolved, Sees::FsEvents));
        }
        found
    }

    fn report(&mut self, kind: notify::EventKind, path: std::path::PathBuf) {
        self.queue
            .push(Reported::Event(notify::Event::new(kind).add_path(path)));
    }

    /// The events the backend reports for what it reported, as it reads it:
    /// a watch the system ended takes every claim on it back first.
    fn read(&mut self, reported: Reported) -> Vec<notify::Event> {
        match reported {
            Reported::Event(event) => vec![event],
            Reported::Ended(key) => {
                self.kernel.remove(&key);
                self.claims
                    .end(key)
                    .into_iter()
                    .map(|path| {
                        self.kinds.remove(&path);
                        notify::Event::new(notify::EventKind::Remove(
                            notify::event::RemoveKind::Other,
                        ))
                        .add_path(path)
                    })
                    .collect()
            }
        }
    }

    /// An entry of `path`'s folder made, removed or renamed, or written:
    /// `named` as inotify and FSEvents report it, by name; kqueue reports
    /// any but a write as a change to the folder alone.
    fn entry(&mut self, path: &std::path::Path, named: notify::EventKind, written: bool) {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        for (at, sees) in self.watchers(folder) {
            match sees {
                Sees::Inotify | Sees::FsEvents => self.report(named, at.join(name)),
                Sees::Kqueue if !written => {
                    self.report(
                        notify::EventKind::Modify(notify::event::ModifyKind::Any),
                        at,
                    );
                }
                Sees::Kqueue => {}
            }
        }
    }

    /// The watches through a handle on `folder` itself, by key.
    fn own_watches(&self, folder: &std::path::Path) -> Vec<u64> {
        let Some(id) = crate::config::folder_id(folder) else {
            return Vec::new();
        };
        self.kernel
            .iter()
            .filter(|(_, watch)| watch.id == id && watch.live)
            .map(|(key, _)| *key)
            .collect()
    }

    /// Reports `kind` under each path claiming `key`.
    fn report_claims(&mut self, key: u64, kind: notify::EventKind) {
        for path in self.claims.paths(key) {
            self.report(kind, path);
        }
    }

    fn report_rescan(&mut self) {
        self.queue.push(Reported::Event(
            notify::Event::new(notify::EventKind::Other).set_flag(notify::event::Flag::Rescan),
        ));
    }

    fn create_dir(&mut self, path: &std::path::Path) {
        fs_err::create_dir(path).unwrap();
        self.entry(
            path,
            notify::EventKind::Create(notify::event::CreateKind::Folder),
            false,
        );
    }

    fn create_dirs(&mut self, path: &std::path::Path) {
        if fs_err::symlink_metadata(path).is_ok() {
            return;
        }
        if let Some(parent) = path.parent() {
            self.create_dirs(parent);
        }
        self.create_dir(path);
    }

    /// Writes `text` to `path` in place, making it if it is not there.
    fn write(&mut self, path: &std::path::Path, text: &str) {
        if fs_err::symlink_metadata(path).is_err() {
            fs_err::write(path, "").unwrap();
            self.entry(
                path,
                notify::EventKind::Create(notify::event::CreateKind::File),
                false,
            );
        }
        fs_err::write(path, text).unwrap();
        self.entry(
            path,
            notify::EventKind::Modify(notify::event::ModifyKind::Data(
                notify::event::DataChange::Any,
            )),
            true,
        );
    }

    /// Writes `text` to `path` as an editor saves: a new file renamed over.
    fn save(&mut self, path: &std::path::Path, text: &str) {
        let saving = path.with_file_name(".saving");
        self.write(&saving, text);
        self.rename(&saving, path);
    }

    fn symlink(&mut self, target: impl AsRef<std::path::Path>, path: &std::path::Path) {
        std::os::unix::fs::symlink(target, path).unwrap();
        self.entry(
            path,
            notify::EventKind::Create(notify::event::CreateKind::File),
            false,
        );
    }

    /// Points the link `path` at `target`.
    fn repoint(&mut self, path: &std::path::Path, target: impl AsRef<std::path::Path>) {
        self.remove_entry(path);
        self.symlink(target, path);
    }

    /// Removes `path`, below it first if it is a folder.
    fn remove_entry(&mut self, path: &std::path::Path) {
        let Ok(metadata) = fs_err::symlink_metadata(path) else {
            return;
        };
        if !metadata.is_dir() {
            self.entry(
                path,
                notify::EventKind::Remove(notify::event::RemoveKind::File),
                false,
            );
            fs_err::remove_file(path).unwrap();
            return;
        }
        make_writable(path);
        let mut entries: Vec<_> = std::fs::read_dir(path)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .collect();
        entries.sort();
        for entry in entries {
            self.remove_entry(&entry);
        }
        self.gone(path);
        self.entry(
            path,
            notify::EventKind::Remove(notify::event::RemoveKind::Folder),
            false,
        );
        fs_err::remove_dir(path).unwrap();
    }

    /// The folder `path` about to be removed, as its own watches report it:
    /// inotify reports it removed and ends the watch; kqueue reports it
    /// removed and nothing after; FSEvents reports it removed.
    fn gone(&mut self, path: &std::path::Path) {
        let removed = notify::EventKind::Remove(notify::event::RemoveKind::Folder);
        for key in self.own_watches(path) {
            self.report_claims(key, removed);
            match self.model {
                Model::Inotify => self.end(key),
                Model::Mac => {
                    if let Some(watch) = self.kernel.get_mut(&key) {
                        watch.live = false;
                    }
                }
            }
        }
        if let Ok(resolved) = fs_err::canonicalize(path)
            && self.by_path.contains(&resolved)
        {
            self.report(removed, resolved);
        }
    }

    /// The system ends the watch `key` (inotify's `IN_IGNORED`): it reports
    /// nothing more, and the backend finds it ended as it reads it.
    fn end(&mut self, key: u64) {
        if let Some(watch) = self.kernel.get_mut(&key) {
            watch.live = false;
        }
        self.queue.push(Reported::Ended(key));
    }

    fn rename(&mut self, from: &std::path::Path, to: &std::path::Path) {
        use notify::event::{ModifyKind::Name, RenameMode};
        self.entry(
            from,
            notify::EventKind::Modify(Name(RenameMode::From)),
            false,
        );
        let moved = notify::EventKind::Modify(Name(RenameMode::From));
        for key in self.own_watches(from) {
            self.report_claims(key, moved);
        }
        fs_err::rename(from, to).unwrap();
        self.entry(to, notify::EventKind::Modify(Name(RenameMode::To)), false);
    }

    /// Swaps two folders by name.
    fn swap(&mut self, a: &std::path::Path, b: &std::path::Path) {
        let between = a.with_file_name(".swapping");
        self.rename(a, &between);
        self.rename(b, a);
        self.rename(&between, b);
    }

    fn chmod(&mut self, path: &std::path::Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        let changed = notify::EventKind::Modify(notify::event::ModifyKind::Metadata(
            notify::event::MetadataKind::Any,
        ));
        fs_err::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        for key in self.own_watches(path) {
            self.report_claims(key, changed);
        }
        if let Ok(resolved) = fs_err::canonicalize(path)
            && self.by_path.contains(&resolved)
        {
            self.report(changed, resolved);
        }
        // kqueue reports no change to an entry's attributes.
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        for (at, sees) in self.watchers(folder) {
            if sees != Sees::Kqueue {
                self.report(changed, at.join(name));
            }
        }
    }

    /// The system ends a watch, or stops reporting it (a file system
    /// unmounted): inotify ends the settings folder's watch; kqueue's
    /// descriptor on the folder it is in is revoked.
    fn drop_watch(&mut self, home: &std::path::Path) {
        match self.model {
            Model::Inotify => {
                for key in self.own_watches(&home.join("dot/river-pilot")) {
                    self.end(key);
                }
            }
            Model::Mac => {
                for key in self.own_watches(&home.join("dot")) {
                    self.report_claims(
                        key,
                        notify::EventKind::Remove(notify::event::RemoveKind::Folder),
                    );
                    if let Some(watch) = self.kernel.get_mut(&key) {
                        watch.live = false;
                    }
                }
            }
        }
    }

    /// What the watcher should record as held: each path claiming a watch
    /// through a handle, with the folder its watch holds (none for a claim
    /// on a watch given up), and each folder held by path; and whether
    /// every watch held has a claim.
    #[allow(clippy::type_complexity)]
    fn held(
        &self,
    ) -> (
        BTreeMap<std::path::PathBuf, (Option<crate::config::FolderId>, crate::config::WatchFor)>,
        bool,
    ) {
        let mut held = BTreeMap::new();
        for (path, key) in self.claims.claims() {
            let watch = self.kinds.get(path).copied();
            held.insert(
                path.clone(),
                (
                    self.kernel.get(key).map(|watch| watch.id),
                    watch.unwrap_or(crate::config::WatchFor::Names),
                ),
            );
        }
        for path in &self.by_path {
            held.insert(path.clone(), (None, crate::config::WatchFor::Contents));
        }
        let claimed = self
            .kernel
            .keys()
            .all(|key| self.claims.keys().any(|claimed| claimed == key));
        (held, claimed)
    }
}

/// A change the sequence test makes (`every_short_sequence`).
#[derive(Clone, Copy, Debug)]
enum Step {
    /// The target removed.
    Remove(Target),
    /// The target made, where it is missing.
    Make(Target),
    /// The target renamed away.
    Rename(Target),
    /// The target replaced under its own name.
    Replace(Target),
    /// The target moved away and back at once.
    MoveAwayAndBack(Target),
    /// The target folder's permissions changed (write turned off or on).
    Chmod(Target),
    /// The link `links/m`, which a later settings file leads through, moved
    /// from the link one earlier settings file leads through to another's.
    Retarget,
    /// A settings file's link to a file in a folder of its own (`extra`)
    /// made, or removed: a folder to watch added or dropped, the settings
    /// folder still watched.
    LinkSetting,
    /// The folder the settings folder is in swapped for another around the
    /// next watch made through a handle, and swapped back once it is.
    SwapDuringAdd,
    /// The next folder watched through a handle made a link to another
    /// folder watched while it is opened, and put back once the watch is.
    AliasDuringAdd,
    /// The next watch made through a handle refused.
    FailAdd,
    /// The settings folder refused the next time watches by path are made.
    FailMade,
    /// The system ends a watch, or stops reporting it (`drop_watch`).
    DropWatch,
    /// The events of the next change dropped (`Rescan` instead).
    Overflow,
}

/// What a step changes.
#[derive(Clone, Copy, Debug)]
enum Target {
    /// The settings folder, `home/dot/river-pilot`.
    Settings,
    /// The folder it is in, `home/dot`.
    Parent,
    /// The link to it, `home/.config/river-pilot`.
    Link,
}

/// Every step the sequence test takes.
fn watcher_steps() -> Vec<Step> {
    let mut steps = Vec::new();
    for target in [Target::Settings, Target::Parent, Target::Link] {
        steps.extend([
            Step::Remove(target),
            Step::Make(target),
            Step::Rename(target),
            Step::Replace(target),
            Step::MoveAwayAndBack(target),
        ]);
    }
    steps.extend([
        Step::Chmod(Target::Settings),
        Step::Chmod(Target::Parent),
        Step::Retarget,
        Step::LinkSetting,
        Step::SwapDuringAdd,
        Step::AliasDuringAdd,
        Step::FailAdd,
        Step::FailMade,
        Step::DropWatch,
        Step::Overflow,
    ]);
    steps
}

/// The settings files the sequence test's layout links to files elsewhere
/// (`make_layout`), each with where its link leads.
const LINKED_SETTINGS: [(&str, &str); 3] = [
    ("send-after-turn.toml", "../../links/l"),
    ("shared-daemon.toml", "../../links/n"),
    ("memory.toml", "../../links/m"),
];

/// The sequence test's layout below `home`: the settings folder
/// `dot/river-pilot`, through the link `.config/river-pilot`, and another to swap it
/// for; settings files linked through `links` (one, `memory.toml`, through
/// a link the two others' lead through) to files in `values`.
fn make_layout(home: &std::path::Path) {
    fs_err::create_dir_all(home.join(".config")).unwrap();
    fs_err::create_dir_all(home.join("links")).unwrap();
    fs_err::create_dir_all(home.join("values")).unwrap();
    fs_err::create_dir_all(home.join("extra")).unwrap();
    fs_err::write(home.join("extra/chat.toml"), "").unwrap();
    fs_err::write(home.join("values/on.toml"), "enabled = true\n").unwrap();
    fs_err::write(home.join("values/off.toml"), "enabled = false\n").unwrap();
    std::os::unix::fs::symlink("../values/on.toml", home.join("links/l")).unwrap();
    std::os::unix::fs::symlink("../values/off.toml", home.join("links/n")).unwrap();
    std::os::unix::fs::symlink("l", home.join("links/m")).unwrap();
    for tree in ["dot", "dot.other"] {
        let settings = home.join(tree).join("river-pilot");
        fs_err::create_dir_all(&settings).unwrap();
        fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
        for (file, target) in LINKED_SETTINGS {
            std::os::unix::fs::symlink(target, settings.join(file)).unwrap();
        }
    }
    std::os::unix::fs::symlink("../dot/river-pilot", home.join(".config/river-pilot")).unwrap();
}

/// Makes `path` writable again below, as a test's cleanup must.
fn make_writable(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(metadata) = fs_err::symlink_metadata(path)
        && metadata.is_dir()
    {
        fs_err::set_permissions(path, std::fs::Permissions::from_mode(0o755)).ok();
        if let Ok(listing) = std::fs::read_dir(path) {
            for entry in listing.flatten() {
                make_writable(&entry.path());
            }
        }
    }
}

/// Makes the change `step` below `home`, through `fs`, which reports it;
/// steps that tell the double what to do make no change.
fn apply_step(fs: &mut FakeBackend, home: &std::path::Path, step: Step) {
    use std::os::unix::fs::PermissionsExt;
    let path = |target| match target {
        Target::Settings => home.join("dot/river-pilot"),
        Target::Parent => home.join("dot"),
        Target::Link => home.join(".config/river-pilot"),
    };
    let exists = |at: &std::path::Path| fs_err::symlink_metadata(at).is_ok();
    // A change in a folder whose write is turned off cannot be made, and is
    // not.
    let open = |target| {
        let mut at = path(target);
        while let Some(parent) = at.parent() {
            at = parent.to_path_buf();
            if let Ok(metadata) = fs_err::metadata(&at) {
                return metadata.permissions().mode() & 0o200 != 0;
            }
        }
        true
    };
    let make = |fs: &mut FakeBackend, target| match target {
        Target::Link => fs.symlink("../dot/river-pilot", &path(Target::Link)),
        Target::Settings | Target::Parent => {
            fs.create_dirs(&home.join("dot/river-pilot"));
            fs.write(&home.join("dot/river-pilot/config.toml"), &font_size(12.0));
        }
    };
    let away = |target| {
        let at = path(target);
        at.with_file_name(format!(
            "{}.away",
            at.file_name().unwrap().to_string_lossy()
        ))
    };
    match step {
        Step::Remove(target)
        | Step::Make(target)
        | Step::Rename(target)
        | Step::Replace(target)
        | Step::MoveAwayAndBack(target)
            if !open(target) => {}
        Step::Remove(target) if exists(&path(target)) => fs.remove_entry(&path(target)),
        Step::Make(target) if !exists(&path(target)) => make(fs, target),
        Step::Rename(target) if exists(&path(target)) => {
            fs.remove_entry(&away(target));
            fs.rename(&path(target), &away(target));
        }
        Step::Replace(target) if exists(&path(target)) => {
            fs.remove_entry(&away(target));
            fs.rename(&path(target), &away(target));
            make(fs, target);
        }
        Step::MoveAwayAndBack(target) if exists(&path(target)) => {
            fs.remove_entry(&away(target));
            fs.rename(&path(target), &away(target));
            fs.rename(&away(target), &path(target));
        }
        Step::Chmod(target) if exists(&path(target)) => {
            let at = path(target);
            let mode = fs_err::metadata(&at).unwrap().permissions().mode() & 0o777;
            fs.chmod(&at, if mode == 0o755 { 0o555 } else { 0o755 });
        }
        Step::Retarget => {
            let link = home.join("links/m");
            let to = if fs_err::read_link(&link)
                .is_ok_and(|to| to.as_path() == std::path::Path::new("l"))
            {
                "n"
            } else {
                "l"
            };
            fs.repoint(&link, to);
        }
        // A link made in the settings folder needs its write.
        Step::LinkSetting
            if fs_err::metadata(path(Target::Settings))
                .is_ok_and(|folder| folder.permissions().mode() & 0o200 != 0) =>
        {
            let link = home.join("dot/river-pilot/chat.toml");
            if exists(&link) {
                fs.remove_entry(&link);
            } else {
                fs.symlink("../../extra/chat.toml", &link);
            }
        }
        Step::SwapDuringAdd => {
            fs.faults.swap = Some((home.join("dot"), home.join("dot.other")));
        }
        Step::AliasDuringAdd => {
            fs.faults.alias = fs_err::canonicalize(home)
                .ok()
                .map(|below| (below.join("values"), below));
        }
        Step::FailAdd => fs.faults.add = true,
        Step::FailMade => {
            fs.faults.made = fs_err::canonicalize(home.join("dot/river-pilot")).ok();
        }
        Step::DropWatch => fs.drop_watch(home),
        _ => {}
    }
}

/// The settings the sequence test checks are applied as their files say.
fn applied(config: &crate::config::Config) -> (f64, bool, bool, bool) {
    (
        config.editor.font_size,
        config.send_after_turn.enabled,
        config.shared_daemon.enabled,
        config.memory.enabled,
    )
}

/// One run of the sequence test: `steps` taken in turn below `home`
/// through `fs`, with the watcher's handler and passes run in this thread
/// on `fs`, each step's events handed over one at a time, a pass after
/// each (`each`), or all of them, then the passes; events reported while
/// the watcher watches a folder are handed over after its pass, in turn.
/// After every event and every pass, what the watcher records is what `fs`
/// holds; once the passes settle, every folder the settings lead through is
/// held as it is now. Then the settings applied are what their files say,
/// a change to the config file and to each linked settings file's file
/// applies, and an off a refusing folder held in memory is written once
/// the folder takes writes again. Where the double was told to refuse a
/// watch, a pass follows first, as any change asks for one.
#[allow(clippy::too_many_lines)]
fn run_sequence(
    core: &crate::app::Core,
    home: &std::path::Path,
    steps: &[Step],
    model: Model,
    each: bool,
    size: f64,
) {
    use std::os::unix::fs::PermissionsExt;
    let config = crate::config::file();
    make_writable(home);
    fs_err::remove_dir_all(home).ok();
    make_layout(home);
    *core.state.config.lock() = crate::config::load(&config).unwrap();
    let fs = std::cell::RefCell::new(FakeBackend::new(model));
    let watching = parking_lot::Mutex::new(crate::config::Watching::new(
        crate::config::WatchedSettings::beside(&config),
    ));
    let what = format!("{steps:?} ({model:?}, each event: {each})");
    let asked = std::cell::Cell::new(true);
    let hold = |after: &str| {
        let recorded: BTreeMap<_, _> = watching
            .lock()
            .installed()
            .iter()
            .map(|(path, watched)| (path.clone(), (watched.id, watched.watch)))
            .collect();
        let fs = fs.borrow();
        let (held, claimed) = fs.held();
        assert!(claimed, "{what}, after {after}: a watch held with no claim");
        assert_eq!(
            recorded.keys().collect::<Vec<_>>(),
            held.keys().collect::<Vec<_>>(),
            "{what}, after {after}: recorded is not held"
        );
        for (path, (id, watch)) in &held {
            let (recorded_id, recorded_watch) = recorded[path];
            assert_eq!(
                recorded_watch,
                *watch,
                "{what}, after {after}: {} held for another use",
                path.display()
            );
            if fs.model == Model::Inotify || *watch == crate::config::WatchFor::Names {
                assert_eq!(
                    Some(recorded_id),
                    *id,
                    "{what}, after {after}: {} recorded as another folder than held",
                    path.display()
                );
            }
        }
    };
    let settle = || {
        let mut passes = 0;
        while asked.replace(false) {
            passes += 1;
            assert!(passes < 64, "{what}: the passes never settle");
            let (pass, _) =
                crate::config::reconcile_backend(&mut *fs.borrow_mut(), &config, &watching);
            hold("a pass");
            if pass == crate::config::Pass::Again {
                asked.set(true);
            }
            crate::config::after_pass(core, pass, &watching);
        }
    };
    // Hands over everything reported, and what is reported meanwhile; with
    // `overflow`, what was reported is dropped, and `Rescan` reported
    // instead.
    let deliver = |overflow: bool| {
        if overflow {
            let mut fs = fs.borrow_mut();
            fs.queue.clear();
            fs.report_rescan();
        }
        loop {
            let reported = std::mem::take(&mut fs.borrow_mut().queue);
            if reported.is_empty() {
                settle();
                if fs.borrow().queue.is_empty() {
                    return;
                }
                continue;
            }
            for reported in reported {
                let events = fs.borrow_mut().read(reported);
                for event in &events {
                    crate::config::seen(core, &watching, &|| asked.set(true), event);
                    hold(&format!("{event:?}"));
                    if each {
                        settle();
                    }
                }
            }
            settle();
        }
    };
    deliver(false);
    hold("the start");
    // Events dropped: those of the next step that reports any.
    let mut overflow = false;
    for step in steps {
        if let Step::Overflow = step {
            overflow = true;
            continue;
        }
        apply_step(&mut fs.borrow_mut(), home, *step);
        let reported = !fs.borrow().queue.is_empty();
        deliver(overflow && reported);
        overflow &= !reported;
    }
    if overflow {
        deliver(true);
    }
    {
        let mut fs = fs.borrow_mut();
        fs.faults.swap = None;
        fs.faults.alias = None;
    }
    // A watch refused is asked for again by the next pass, which any change
    // asks for.
    if steps
        .iter()
        .any(|step| matches!(step, Step::FailAdd | Step::FailMade))
    {
        let mut fs = fs.borrow_mut();
        fs.faults = Faults::default();
        drop(fs);
        asked.set(true);
        deliver(false);
    }
    // Every folder writable again.
    for folder in [
        home.to_path_buf(),
        home.join("dot"),
        home.join("dot/river-pilot"),
    ] {
        if fs_err::symlink_metadata(&folder).is_ok_and(|metadata| metadata.is_dir())
            && fs_err::metadata(&folder).unwrap().permissions().mode() & 0o777 != 0o755
        {
            fs.borrow_mut().chmod(&folder, 0o755);
        }
    }
    deliver(false);
    // Settled: every folder the settings lead through is held as it is now.
    {
        let fs = fs.borrow();
        for folder in crate::config::WatchedSettings::beside(&config).folders() {
            let Some(id) = crate::config::folder_id(folder) else {
                continue;
            };
            let held = fs.held().0;
            let by_path = model == Model::Mac
                && held
                    .get(folder)
                    .is_some_and(|(_, watch)| *watch == crate::config::WatchFor::Contents);
            let live = fs.claims.key(folder).and_then(|key| fs.kernel.get(&key));
            assert!(
                by_path || live.is_some_and(|watch| watch.id == id && watch.live),
                "{what}: {} is not watched as it is",
                folder.display()
            );
        }
    }
    let settles_as_written = |after: &str| {
        assert_eq!(
            applied(&core.state.config.lock()),
            applied(&crate::config::load(&config).unwrap()),
            "{what}, after {after}: the settings applied are not what their files say"
        );
    };
    settles_as_written("the steps");
    // A change to the config file where the settings lead, made there first
    // if it is missing.
    {
        let mut fs = fs.borrow_mut();
        let link = home.join(".config/river-pilot");
        if fs_err::symlink_metadata(&link).is_err() {
            fs.symlink("../dot/river-pilot", &link);
        }
        fs.create_dirs(&home.join("dot/river-pilot"));
        fs.save(&home.join("dot/river-pilot/config.toml"), &font_size(size));
    }
    deliver(false);
    assert_eq!(
        core.state.config.lock().editor.font_size,
        size,
        "{what}: a change to the config file was not applied"
    );
    settles_as_written("a change to the config file");
    // A change to the file each linked settings file leads to.
    for (file, _) in LINKED_SETTINGS {
        let Ok(end) = fs_err::canonicalize(home.join("dot/river-pilot").join(file)) else {
            continue;
        };
        let was = fs_err::read_to_string(&end).unwrap();
        let now = if was.contains("true") {
            "enabled = false\n"
        } else {
            "enabled = true\n"
        };
        fs.borrow_mut().write(&end, now);
        deliver(false);
        settles_as_written(&format!("a change to where {file} leads"));
    }
}

/// Every sequence of up to two steps (`watcher_steps`: removing, making,
/// renaming, replacing, and moving away and back the settings folder, the
/// folder it is in and the link to it; changing their permissions; a link
/// that a later settings file leads through moved between two that earlier
/// ones lead through; a folder above swapped, or a folder made a link to
/// another one watched, while a watch is made; a watch refused, made by
/// path or through a handle; a watch ended by the system; events dropped),
/// each on a fresh layout with the backend double (`FakeBackend`) as
/// `model`'s system holds watches and reports changes, its events handed
/// over as `each` says (`run_sequence`).
fn every_short_sequence(test: &str, model: Model, each: bool) {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("home/.config/river-pilot");
    if config_subprocess(test, &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())]) {
        return;
    }
    let home = crate::config::directory()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (sent, _heard) = mpsc::channel();
    let core =
        crate::session_tests::core_with(root.path(), Arc::new(SettingsBroadcasts(sent))).unwrap();
    let steps = watcher_steps();
    let mut sequences = Vec::new();
    for first in &steps {
        sequences.push(vec![*first]);
        for second in &steps {
            sequences.push(vec![*first, *second]);
        }
    }
    let started = Instant::now();
    for (index, sequence) in sequences.iter().enumerate() {
        // A size the editor takes (up to 32), other than the layout's.
        let size = 20.0 + f64::from(u32::try_from(index % 10).unwrap());
        run_sequence(&core, &home, sequence, model, each, size);
    }
    eprintln!(
        "{} sequences of {} steps, {model:?}, each event: {each}, in {:.1} s",
        sequences.len(),
        steps.len(),
        started.elapsed().as_secs_f64()
    );
    make_writable(&home);
}

/// `every_short_sequence` as inotify holds watches and reports changes, a
/// pass after each event.
#[test]
fn the_config_watcher_holds_what_inotify_holds_through_every_short_sequence_event_by_event() {
    every_short_sequence(
        "the_config_watcher_holds_what_inotify_holds_through_every_short_sequence_event_by_event",
        Model::Inotify,
        true,
    );
}

/// `every_short_sequence` as inotify holds watches and reports changes, the
/// passes after all of a change's events.
#[test]
fn the_config_watcher_holds_what_inotify_holds_through_every_short_sequence_all_at_once() {
    every_short_sequence(
        "the_config_watcher_holds_what_inotify_holds_through_every_short_sequence_all_at_once",
        Model::Inotify,
        false,
    );
}

/// `every_short_sequence` as FSEvents and kqueue hold watches and report
/// changes, a pass after each event.
#[test]
fn the_config_watcher_holds_what_fsevents_and_kqueue_hold_through_every_short_sequence_event_by_event()
 {
    every_short_sequence(
        "the_config_watcher_holds_what_fsevents_and_kqueue_hold_through_every_short_sequence_event_by_event",
        Model::Mac,
        true,
    );
}

/// `every_short_sequence` as FSEvents and kqueue hold watches and report
/// changes, the passes after all of a change's events.
#[test]
fn the_config_watcher_holds_what_fsevents_and_kqueue_hold_through_every_short_sequence_all_at_once()
{
    every_short_sequence(
        "the_config_watcher_holds_what_fsevents_and_kqueue_hold_through_every_short_sequence_all_at_once",
        Model::Mac,
        false,
    );
}

/// Two folders a test swaps, and swaps back, around a watch the watcher
/// makes.
type Swap = Option<(std::path::PathBuf, std::path::PathBuf)>;

/// Each change of the sequence test (`watcher_steps`) that the system makes
/// itself, made on the real watcher, on a fresh layout, for what a double
/// cannot show of the system's own events: the settings then apply as their
/// files say, a change to the config file applies, and an off a folder
/// refused is written once it takes writes. A folder above swapped and back
/// is swapped around the next watch the watcher makes
/// (`Following::BeforeAdd`, `Following::Added`), with the settings folder
/// replaced after; events dropped are handed over as notify reports them
/// (`ConfigWatcher::deliver`), after the settings folder is replaced.
#[test]
#[allow(clippy::too_many_lines)]
fn the_config_watcher_follows_each_change_on_the_real_backends() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("home/.config/river-pilot");
    if config_subprocess(
        "the_config_watcher_follows_each_change_on_the_real_backends",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let config = crate::config::file();
    let home = crate::config::directory()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let _writable = WritableOnDrop(home.clone());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (sent, heard) = mpsc::channel();
    let core =
        crate::session_tests::core_with(root.path(), Arc::new(SettingsBroadcasts(sent))).unwrap();
    let mut sequences: Vec<Vec<Step>> = watcher_steps()
        .into_iter()
        .filter(|step| {
            !matches!(
                step,
                Step::SwapDuringAdd
                    | Step::AliasDuringAdd
                    | Step::FailAdd
                    | Step::FailMade
                    | Step::DropWatch
                    | Step::Overflow
            )
        })
        .map(|step| vec![step])
        .collect();
    sequences.push(vec![Step::SwapDuringAdd, Step::Replace(Target::Settings)]);
    sequences.push(vec![Step::Overflow, Step::Replace(Target::Settings)]);
    // Two folders to swap around the next watch made, and whether they are.
    let swap: Arc<parking_lot::Mutex<(Swap, bool)>> =
        Arc::new(parking_lot::Mutex::new((None, false)));
    let swapping = swap.clone();
    on_following(move |step| match step {
        crate::config::Following::BeforeAdd(_) => {
            let mut swap = swapping.lock();
            if let (Some((a, b)), false) = &*swap
                && a.is_dir()
                && b.is_dir()
            {
                swap_folders(a, b);
                swap.1 = true;
            }
        }
        crate::config::Following::Added(_) => {
            let mut swap = swapping.lock();
            if let (Some((a, b)), true) = &*swap {
                swap_folders(a, b);
                *swap = (None, false);
            }
        }
        _ => {}
    });
    // The changes are the system's own here: a double that holds no watch
    // makes them, and reports nothing.
    let mut fs = FakeBackend::new(Model::Inotify);
    for (index, sequence) in sequences.iter().enumerate() {
        let what = format!("{sequence:?}");
        core.state.watcher.lock().take();
        make_writable(&home);
        fs_err::remove_dir_all(&home).ok();
        make_layout(&home);
        *core.state.config.lock() = crate::config::load(&config).unwrap();
        crate::config::watch(&core).unwrap();
        quiet(&core, &heard);
        let mut overflow = false;
        for step in sequence {
            match step {
                Step::SwapDuringAdd => {
                    *swap.lock() = (Some((home.join("dot"), home.join("dot.other"))), false);
                }
                Step::Overflow => overflow = true,
                _ => {
                    apply_step(&mut fs, &home, *step);
                    if overflow {
                        let dropped = notify::Event::new(notify::EventKind::Other)
                            .set_flag(notify::event::Flag::Rescan);
                        core.state
                            .watcher
                            .lock()
                            .as_ref()
                            .unwrap()
                            .deliver(&core, &dropped);
                        overflow = false;
                    }
                    // Each change handled before the next: what a sequence
                    // does is the same on every run.
                    settle(&core);
                }
            }
        }
        fs.queue.clear();
        quiet(&core, &heard);
        *swap.lock() = (None, false);
        // The settings apply as their files say, once the changes the
        // watcher sees through a handle are handled.
        assert_eq!(
            applied(&core.state.config.lock()),
            applied(&crate::config::load(&config).unwrap()),
            "{what}: the settings applied are not what their files say"
        );
        // A change to the config file where the settings lead, made there
        // first if it is missing.
        make_writable(&home);
        let link = home.join(".config/river-pilot");
        if fs_err::symlink_metadata(&link).is_err() {
            std::os::unix::fs::symlink("../dot/river-pilot", &link).unwrap();
        }
        fs_err::create_dir_all(home.join("dot/river-pilot")).unwrap();
        // A size the editor takes (up to 32), other than the layout's.
        let size = 20.0 + f64::from(u32::try_from(index % 10).unwrap());
        save_by_rename(&home.join("dot/river-pilot/config.toml"), &font_size(size));
        broadcast_with_font_size(
            &core,
            &heard,
            size,
            &format!("{what}: a change to the config file"),
        );
    }
    core.state.watcher.lock().take();
    make_writable(&home);
}

/// A folder already watched reached, while a watch of another folder is
/// made, through a link put where the other folder was (inotify gives the
/// folder watched the watch it has): the other folder, put back, is watched
/// again, and the first keeps its watch, so a later change in it is still
/// noticed.
#[cfg(target_os = "linux")]
#[test]
fn the_config_watcher_keeps_a_folder_s_watch_when_another_path_reached_it_for_a_moment() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_keeps_a_folder_s_watch_when_another_path_reached_it_for_a_moment",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let other = settings.with_file_name("other");
    let away = settings.with_file_name("away");
    fs_err::create_dir_all(&other).unwrap();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    fs_err::write(other.join("chat.toml"), "").unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let target = fs_err::canonicalize(&other).unwrap();
    let (link, put) = (settings.clone(), (other.clone(), away.clone()));
    let linked = std::sync::atomic::AtomicBool::new(false);
    let back = std::sync::atomic::AtomicBool::new(false);
    on_following(move |step| match step {
        crate::config::Following::BeforeAdd(folder)
            if *folder == target && !linked.swap(true, Ordering::SeqCst) =>
        {
            fs_err::rename(&put.0, &put.1).unwrap();
            std::os::unix::fs::symlink(&link, &put.0).unwrap();
        }
        crate::config::Following::Added(folder)
            if *folder == target
                && linked.load(Ordering::SeqCst)
                && !back.swap(true, Ordering::SeqCst) =>
        {
            fs_err::remove_file(&put.0).unwrap();
            fs_err::rename(&put.1, &put.0).unwrap();
        }
        _ => {}
    });
    // A settings file's link has the watcher watch the other folder.
    std::os::unix::fs::symlink("../other/chat.toml", settings.join("chat.toml")).unwrap();
    quiet(&core, &heard);
    save_by_rename(&settings.join("config.toml"), &font_size(19.0));
    broadcast_with_font_size(&core, &heard, 19.0, "a change in the folder watched first");
    core.state.watcher.lock().take();
}

/// A settings file that leads through a link which earlier settings files
/// lead through, moved to another such link in a folder watched for its
/// names alone (kqueue reports the folder changed, no entry): which file the
/// setting is read from changed, so the change is followed, though every
/// path and folder answered for is the same.
#[test]
fn the_config_watcher_notices_a_link_moved_between_links_other_settings_lead_through() {
    use notify::event::{EventKind, ModifyKind};
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("home/.config/river-pilot");
    if config_subprocess(
        "the_config_watcher_notices_a_link_moved_between_links_other_settings_lead_through",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let home = crate::config::directory()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    make_layout(&home);
    let path = crate::config::file();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let (_root, core) = crate::session_tests::core().unwrap();
    *core.state.config.lock() = crate::config::load(&path).unwrap();
    let watched = crate::config::WatchedSettings::beside(&path);
    assert!(core.state.config.lock().memory.enabled);
    repoint(&home.join("links/m"), "n");
    let changed = notify::Event::new(EventKind::Modify(ModifyKind::Any))
        .add_path(fs_err::canonicalize(home.join("links")).unwrap());
    assert_eq!(
        watched.handle(&core, &changed),
        crate::config::Handled::Moved,
        "a link moved between links other settings lead through went unnoticed"
    );
}

/// A folder the backend could not take when its watches by path were made
/// (`Backend::made`) is not recorded as watched, and the next pass asks for
/// it again, and records it once taken.
#[test]
fn the_config_watcher_records_a_folder_watched_by_path_only_once_its_backend_takes_it() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_records_a_folder_watched_by_path_only_once_its_backend_takes_it",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let path = crate::config::file();
    fs_err::write(&path, font_size(12.0)).unwrap();
    let folder = fs_err::canonicalize(crate::config::directory()).unwrap();
    let mut fake = FakeBackend::new(Model::Mac);
    fake.faults.made = Some(folder.clone());
    let watching = parking_lot::Mutex::new(crate::config::Watching::new(
        crate::config::WatchedSettings::beside(&path),
    ));
    let (_, failure) = crate::config::reconcile_backend(&mut fake, &path, &watching);
    assert!(!failure.is_empty(), "the refusal was not reported");
    assert!(!fake.by_path.contains(&folder));
    assert!(
        !watching.lock().installed().contains_key(&folder),
        "a folder the backend refused was recorded as watched"
    );
    // The next pass, which any change asks for, asks for it again.
    let (_, failure) = crate::config::reconcile_backend(&mut fake, &path, &watching);
    assert!(failure.is_empty());
    assert!(fake.by_path.contains(&folder), "it was not asked for again");
    assert_eq!(
        watching
            .lock()
            .installed()
            .get(&folder)
            .map(|watched| watched.watch),
        Some(crate::config::WatchFor::Contents),
        "it was not recorded once taken"
    );
}

/// A folder above the settings changing its permissions (the one the
/// settings folder is in, watched for its names alone) asks for a pass,
/// which writes an off held in memory if the path takes it now: a folder
/// that refused its search refuses every write below it.
#[test]
fn the_config_watcher_runs_a_pass_when_a_folder_above_changes_its_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("above/settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_runs_a_pass_when_a_folder_above_changes_its_permissions",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let _writable = WritableOnDrop(settings.parent().unwrap().to_path_buf());
    let above = settings.parent().unwrap().to_path_buf();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    quiet(&core, &heard);
    let (passed, passes) = mpsc::channel();
    on_following(move |step| {
        if let crate::config::Following::Passed = step {
            let _ = passed.send(());
        }
    });
    fs_err::set_permissions(&above, std::fs::Permissions::from_mode(0o555)).unwrap();
    let ran = passes.recv_timeout(STEP);
    fs_err::set_permissions(&above, std::fs::Permissions::from_mode(0o755)).unwrap();
    ran.expect("no pass followed the folder above changing its permissions");
    core.state.watcher.lock().take();
}

/// A backend that reports a watch ended (inotify's `IN_IGNORED`, kqueue's
/// folder deleted) on a folder whose path still names a folder that looks
/// the same, as one deleted and made again under a reused inode number
/// does: the watch is no longer counted, and is made again; a later change
/// there is noticed.
#[test]
fn the_config_watcher_watches_again_a_folder_its_backend_reports_it_stopped_watching() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_watches_again_a_folder_its_backend_reports_it_stopped_watching",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let folder = fs_err::canonicalize(&settings).unwrap();
    core.state
        .watcher
        .lock()
        .as_mut()
        .unwrap()
        .lose_watch(&folder);
    let (ended, passes) = mpsc::channel();
    on_following(move |step| {
        if let crate::config::Following::Ended { settled: true, .. } = step {
            let _ = ended.send(());
        }
    });
    let stopped = notify::Event::new(notify::EventKind::Remove(notify::event::RemoveKind::Other))
        .add_path(folder);
    core.state
        .watcher
        .lock()
        .as_ref()
        .unwrap()
        .deliver(&core, &stopped);
    passes
        .recv_timeout(STEP)
        .expect("no pass watched the folder again");
    quiet(&core, &heard);
    save_by_rename(&settings.join("config.toml"), &font_size(19.0));
    broadcast_with_font_size(&core, &heard, 19.0, "a change in the folder watched again");
    core.state.watcher.lock().take();
}

/// A folder above the settings swapped for another after a backend has
/// opened a folder below it and before the watch is made, and swapped back
/// once it is: the watch holds the folder opened, the one the settings lead
/// to, and a later change there is noticed.
#[test]
fn the_config_watcher_watches_the_folder_it_opened_through_a_swap_above_before_the_watch() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("top/g/base/settings");
    if config_subprocess(
        "the_config_watcher_watches_the_folder_it_opened_through_a_swap_above_before_the_watch",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    let top = base.parent().unwrap().parent().unwrap().to_path_buf();
    let other = top.with_file_name("other");
    let away = top.with_file_name("away");
    for tree in [&top, &other] {
        for (name, size) in [("first", 12.0), ("second", 13.0)] {
            fs_err::create_dir_all(tree.join("g/base").join(name)).unwrap();
            fs_err::write(
                tree.join("g/base").join(name).join("config.toml"),
                font_size(size),
            )
            .unwrap();
        }
        std::os::unix::fs::symlink("first", tree.join("g/base/settings")).unwrap();
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let second = fs_err::canonicalize(base.join("second")).unwrap();
    let swapped = std::sync::atomic::AtomicBool::new(false);
    let back = std::sync::atomic::AtomicBool::new(false);
    on_following(move |step| match step {
        crate::config::Following::Opened(folder)
            if *folder == second && !swapped.swap(true, Ordering::SeqCst) =>
        {
            fs_err::rename(&top, &away).unwrap();
            fs_err::rename(&other, &top).unwrap();
        }
        // Only once swapped: on macOS a folder of settings files is watched
        // by its path (FSEvents), and never opened.
        crate::config::Following::Added(folder)
            if *folder == second
                && swapped.load(Ordering::SeqCst)
                && !back.swap(true, Ordering::SeqCst) =>
        {
            fs_err::rename(&top, &other).unwrap();
            fs_err::rename(&away, &top).unwrap();
        }
        _ => {}
    });
    repoint(&settings, "second");
    broadcast_with_font_size(&core, &heard, 13.0, "the settings where the link leads");
    quiet(&core, &heard);
    save_by_rename(&settings.join("config.toml"), &font_size(19.0));
    broadcast_with_font_size(
        &core,
        &heard,
        19.0,
        "a change in the folder the settings lead to",
    );
    core.state.watcher.lock().take();
}

/// The settings folder replaced by a link to a folder the watcher already
/// watches for a settings file's link: the folder no longer asked for is
/// unwatched by its path, which now leads to the other folder, and the
/// other folder is still watched; a later change there is noticed.
#[test]
fn the_config_watcher_keeps_watching_a_folder_another_watched_folder_became_a_link_to() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    if config_subprocess(
        "the_config_watcher_keeps_watching_a_folder_another_watched_folder_became_a_link_to",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    let target = base.join("target");
    fs_err::create_dir_all(&settings).unwrap();
    fs_err::create_dir_all(&target).unwrap();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    fs_err::write(target.join("config.toml"), font_size(14.0)).unwrap();
    // A settings file's link has the watcher watch the other folder too.
    fs_err::write(target.join("chat.toml"), "").unwrap();
    std::os::unix::fs::symlink("../target/chat.toml", settings.join("chat.toml")).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    // Replaced in one change, as the watcher sees it: its passes wait on
    // the watcher, held meanwhile.
    {
        let _held = core.state.watcher.lock();
        fs_err::rename(&settings, base.join("away")).unwrap();
        std::os::unix::fs::symlink("target", &settings).unwrap();
    }
    broadcast_with_font_size(&core, &heard, 14.0, "the settings where the link leads");
    quiet(&core, &heard);
    fs_err::write(target.join("config.toml"), font_size(15.0)).unwrap();
    broadcast_with_font_size(&core, &heard, 15.0, "a change in the folder still watched");
    core.state.watcher.lock().take();
}

/// A barrier of the watcher's own folder watch (`drain`) asked for while
/// the watch's thread hands over one event, after another was queued, waits
/// for the other: what it acknowledges is only what was asked for before a
/// read that took every event queued.
#[test]
fn the_config_watcher_s_drain_waits_for_events_queued_before_it_was_asked() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("above/settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_s_drain_waits_for_events_queued_before_it_was_asked",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let above = settings.parent().unwrap().to_path_buf();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    quiet(&core, &heard);
    // The watch's thread is held in its handler of the first change to the
    // folder above, which asks for a pass.
    let (entered, entry) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let released = parking_lot::Mutex::new(released);
    let held = std::sync::atomic::AtomicBool::new(false);
    on_following(move |step| {
        if let crate::config::Following::Asked = step
            && std::thread::current().name() == Some("river-pilot-config-folders")
            && !held.swap(true, Ordering::SeqCst)
        {
            let _ = entered.send(());
            let _ = released.lock().recv();
        }
    });
    let (before, asked) = {
        let slot = core.state.watcher.lock();
        let watcher = slot.as_ref().unwrap();
        (watcher.folder_events(), watcher.when_drain_asked())
    };
    fs_err::set_permissions(&above, std::fs::Permissions::from_mode(0o775)).unwrap();
    entry
        .recv_timeout(STEP)
        .expect("the change to the folder above was not handed over");
    fs_err::set_permissions(&above, std::fs::Permissions::from_mode(0o755)).unwrap();
    // The barrier is asked for once both changes are queued, the first
    // still being handed over.
    let draining = core.clone();
    let drained = std::thread::spawn(move || {
        draining
            .state
            .watcher
            .lock()
            .as_ref()
            .unwrap()
            .drain_folders()
    });
    asked();
    release.send(()).unwrap();
    let handed = drained.join().unwrap();
    assert!(
        handed >= before + 2,
        "the barrier was answered before a change queued before it was handed over"
    );
    core.state.watcher.lock().take();
}

/// On macOS a file reached by a link under a spelling other than its own,
/// on a file system that ignores case, with hard links of other names to
/// the same file: the watcher answers for the file under the spelling the
/// link finds, as the system reports a change to it, not another of its
/// names.
#[cfg(target_os = "macos")]
#[test]
fn the_config_watcher_matches_a_hard_linked_file_under_the_name_its_link_finds() {
    use notify::event::{DataChange, EventKind, ModifyKind};
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_matches_a_hard_linked_file_under_the_name_its_link_finds",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let values = settings.with_file_name("values");
    fs_err::create_dir_all(&values).unwrap();
    fs_err::write(settings.join("config.toml"), "").unwrap();
    fs_err::write(values.join("Actual.toml"), "").unwrap();
    for other in ["a.toml", "b.toml", "z.toml"] {
        fs_err::hard_link(values.join("Actual.toml"), values.join(other)).unwrap();
    }
    std::os::unix::fs::symlink("../values/actual.toml", settings.join("chat.toml")).unwrap();
    let watched = crate::config::WatchedSettings::beside(&crate::config::file());
    let written = notify::Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Any)))
        .add_path(fs_err::canonicalize(&values).unwrap().join("Actual.toml"));
    assert!(
        watched.matches(&written),
        "a change to the file under its own name was not matched"
    );
}

/// On macOS a folder watched by its path (FSEvents) is counted as watched
/// only once the watch is known to report: a file made in the watch's own
/// folder has come through it (`Probe`). Until one made has, it is not.
#[cfg(target_os = "macos")]
#[test]
fn the_config_watcher_counts_a_folder_watched_by_path_only_once_its_watch_reports() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_counts_a_folder_watched_by_path_only_once_its_watch_reports",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let folder = fs_err::canonicalize(&settings).unwrap();
    let values = settings.with_file_name("values");
    fs_err::create_dir_all(&values).unwrap();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    fs_err::write(values.join("chat.toml"), "").unwrap();
    crate::config::HOLD_PROBE_START.store(true, Ordering::SeqCst);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    quiet(&core, &heard);
    assert!(
        !core
            .state
            .watcher
            .lock()
            .as_ref()
            .unwrap()
            .installed()
            .contains_key(&folder),
        "a folder was counted watched before its watch was known to report"
    );
    // A watch made later reports.
    crate::config::HOLD_PROBE_START.store(false, Ordering::SeqCst);
    let (passed, passes) = mpsc::channel();
    on_following(move |step| {
        if let crate::config::Following::Passed = step {
            let _ = passed.send(());
        }
    });
    std::os::unix::fs::symlink("../values/chat.toml", settings.join("chat.toml")).unwrap();
    passes_until(
        &core,
        &passes,
        || {
            core.state
                .watcher
                .lock()
                .as_ref()
                .unwrap()
                .installed()
                .contains_key(&folder)
        },
        "a watch that reports",
    );
    core.state.watcher.lock().take();
}

/// On macOS an FSEvents watch that cannot be made, in place of one that
/// watches the settings folder: the one there was keeps watching it, so a
/// change there still applies, and the next pass, which that change asks
/// for, makes the watch again, with the folder that could not be watched.
#[cfg(target_os = "macos")]
#[test]
fn the_config_watcher_keeps_its_watch_by_path_when_a_new_one_cannot_be_made() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_keeps_its_watch_by_path_when_a_new_one_cannot_be_made",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let folder = fs_err::canonicalize(&settings).unwrap();
    let values = settings.with_file_name("values");
    fs_err::create_dir_all(&values).unwrap();
    let other = fs_err::canonicalize(&values).unwrap();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    fs_err::write(values.join("chat.toml"), "").unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let installed = || core.state.watcher.lock().as_ref().unwrap().installed();
    let (passed, passes) = mpsc::channel();
    on_following(move |step| {
        if let crate::config::Following::Passed = step {
            let _ = passed.send(());
        }
    });
    passes_until(
        &core,
        &passes,
        || installed().contains_key(&folder),
        "the settings folder",
    );
    crate::config::FAIL_NEXT_CONTENTS_WATCH.store(true, Ordering::SeqCst);
    std::os::unix::fs::symlink("../values/chat.toml", settings.join("chat.toml")).unwrap();
    passes_until(
        &core,
        &passes,
        || !crate::config::FAIL_NEXT_CONTENTS_WATCH.load(Ordering::SeqCst),
        "a watch that could not be made",
    );
    quiet(&core, &heard);
    assert!(
        installed().contains_key(&folder),
        "the settings folder lost its watch to one that could not be made"
    );
    save_by_rename(&settings.join("config.toml"), &font_size(19.0));
    broadcast_with_font_size(&core, &heard, 19.0, "a change in the folder still watched");
    passes_until(
        &core,
        &passes,
        || installed().contains_key(&other),
        "the watch made again",
    );
    core.state.watcher.lock().take();
}

/// A file other than the settings, written in each folder the watcher
/// watches, changes nothing: the handler leaves the settings be, and none is
/// broadcast. A change to a folder watched itself, where the settings still
/// lead, leaves them be too: kqueue reports an entry changed in a folder
/// without naming it. A change to the settings still applies after.
#[test]
fn the_config_watcher_reloads_for_no_other_file_in_its_folders() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_reloads_for_no_other_file_in_its_folders",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let watched = crate::config::WatchedSettings::beside(&settings.join("config.toml"));
    for folder in watched.folders() {
        let other = folder.join("other-file");
        fs_err::write(&other, "other").unwrap();
        let made = notify::Event::new(notify::EventKind::Create(notify::event::CreateKind::File))
            .add_path(other.clone());
        assert_eq!(
            watched.handle(&core, &made),
            crate::config::Handled::Ignored,
            "{} is no settings file",
            other.display()
        );
        let changed = notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Any))
            .add_path(folder.clone());
        assert_eq!(
            watched.handle(&core, &changed),
            crate::config::Handled::Ignored,
            "a change in {} moved nothing",
            folder.display()
        );
        fs_err::remove_file(other).unwrap();
    }
    let idle = {
        let mut slot = core.state.watcher.lock();
        let watcher = slot.as_mut().unwrap();
        watcher.drain();
        watcher.when_idle()
    };
    idle();
    assert!(
        heard.try_recv().is_err(),
        "another file reloaded the settings"
    );
    save_by_rename(&settings.join("config.toml"), &font_size(15.0));
    broadcast_with_font_size(
        &core,
        &heard,
        15.0,
        "the settings after other files changed",
    );
    core.state.watcher.lock().take();
}

/// The status bar's own file is a settings file: a change to it reloads
/// the settings, so the window's widgets follow it live.
#[test]
fn the_config_watcher_reloads_for_the_status_bar_file() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_reloads_for_the_status_bar_file",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    let file = settings.canonicalize().unwrap().join("status-bar.toml");
    fs_err::write(&file, "hide = [\"head\"]\n").unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, _heard) = watching_core(root.path());
    assert_eq!(
        core.state.config.lock().status_bar.hide,
        vec!["head".to_owned()]
    );
    let watched = crate::config::WatchedSettings::beside(&settings.join("config.toml"));
    fs_err::write(&file, "hide = [\"build\"]\n").unwrap();
    let changed = notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Any))
        .add_path(file);
    assert_eq!(
        watched.handle(&core, &changed),
        crate::config::Handled::Reloaded,
        "status-bar.toml is one of the settings files"
    );
    assert_eq!(
        core.state.config.lock().status_bar.hide,
        vec!["build".to_owned()]
    );
    core.state.watcher.lock().take();
}

/// A file made beside a settings file's missing target under another
/// spelling, as a file system that ignores case reports it: the handler
/// resolves the settings again, and they lead elsewhere. Linux has both
/// spellings made, and only the other one reported here.
#[test]
fn the_config_watcher_resolves_again_for_a_file_made_beside_a_missing_one() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    let target = dir.path().join("target");
    fs_err::create_dir_all(&target).unwrap();
    std::os::unix::fs::symlink("../target/actual.toml", settings.join("config.toml")).unwrap();
    let watched = crate::config::WatchedSettings::beside(&settings.join("config.toml"));
    fs_err::write(target.join("actual.toml"), font_size(15.0)).unwrap();
    // On a file system that ignores case, the other spelling is there already.
    if !target.join("Actual.toml").exists() {
        fs_err::hard_link(target.join("actual.toml"), target.join("Actual.toml")).unwrap();
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let core =
        crate::session_tests::core_with(root.path(), Arc::new(ConfigEvents::default())).unwrap();
    let made = notify::Event::new(notify::EventKind::Create(notify::event::CreateKind::File))
        .add_path(target.join("Actual.toml"));
    assert_eq!(watched.handle(&core, &made), crate::config::Handled::Moved);
}

/// The watcher watches for their names alone the folders that hold no
/// settings file (a link's, and the folder each folder watched is in),
/// however the folders it watches are added, dropped or replaced. On macOS
/// it holds one descriptor for each (kqueue); on Linux none is left open
/// once a watch is made (inotify holds the folder itself); and none once it
/// is dropped.
#[test]
fn the_config_watcher_watches_by_name_the_folders_without_settings_files() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("base/settings");
    if config_subprocess(
        "the_config_watcher_watches_by_name_the_folders_without_settings_files",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    for (folder, size) in [("one/river-pilot", 12.0), ("two/deep/river-pilot", 13.0)] {
        fs_err::create_dir_all(base.join(folder)).unwrap();
        fs_err::write(base.join(folder).join("config.toml"), font_size(size)).unwrap();
    }
    std::os::unix::fs::symlink("one/river-pilot", &settings).unwrap();
    // The descriptors the process holds for watches, and how many it should
    // hold with `names` folders watched by name.
    let descriptors = crate::folder_watch::open_watch_descriptors;
    let expected = |names: usize| if cfg!(target_os = "macos") { names } else { 0 };
    assert_eq!(descriptors(), 0, "a descriptor before the watcher");
    let (ended, passes) = mpsc::channel();
    on_following(move |step| {
        // The pass holds the watcher: no descriptor opens or closes meanwhile.
        if let crate::config::Following::Ended {
            folders,
            names,
            settled: true,
        } = step
        {
            let _ = ended.send((folders.clone(), *names, descriptors()));
        }
    });
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    // The folder above the link's, the link's own, and the one its settings
    // folder is in.
    assert_eq!(descriptors(), expected(3), "the descriptors at the start");
    // Once the watcher has settled (`settle`): every pass that settled held
    // a descriptor per folder watched by name, and the last watches `folder`
    // as it is now, with `names` folders watched by name; and the settings
    // it reloaded were broadcast.
    let settled = |folder: std::path::PathBuf, names: usize, size: f64, what: &str| {
        use std::os::unix::fs::MetadataExt;
        let folder = fs_err::canonicalize(folder).unwrap();
        let now = fs_err::metadata(&folder).unwrap();
        let now = (folder, (now.dev(), now.ino()));
        broadcast_with_font_size(&core, &heard, size, what);
        let mut last = None;
        for (folders, counted, open) in passes.try_iter() {
            assert_eq!(
                open,
                expected(counted),
                "{what}: a descriptor per folder watched by name"
            );
            last = Some((folders, counted));
        }
        let (folders, counted) =
            last.unwrap_or_else(|| panic!("{what}: no pass settled on the folders"));
        assert!(
            counted == names && folders.contains(&now),
            "{what}: the last pass settled on other folders: {counted} by name, {folders:?}"
        );
    };
    // `one` is dropped, and `two/deep` added.
    repoint(&settings, "two/deep/river-pilot");
    settled(base.join("two/deep"), 3, 13.0, "the link repointed");
    // `two/deep` is replaced under its own name.
    fs_err::rename(base.join("two/deep"), base.join("two/away")).unwrap();
    fs_err::create_dir_all(base.join("two/deep/river-pilot")).unwrap();
    fs_err::write(
        base.join("two/deep/river-pilot/config.toml"),
        font_size(14.0),
    )
    .unwrap();
    settled(base.join("two/deep"), 3, 14.0, "a folder replaced");
    // The settings folder made a folder: only the one it is in is left.
    fs_err::remove_file(&settings).unwrap();
    fs_err::create_dir_all(&settings).unwrap();
    fs_err::write(settings.join("config.toml"), font_size(15.0)).unwrap();
    settled(base.clone(), 1, 15.0, "the link made a folder");
    // Any pass settling since is held to the count as well.
    while let Ok((_, counted, open)) = passes.try_recv() {
        assert_eq!(
            open,
            expected(counted),
            "a descriptor per folder watched by name"
        );
    }
    core.state.watcher.lock().take();
    assert_eq!(descriptors(), 0, "a descriptor after the watcher");
}

#[test]
fn unit_tests_never_resolve_the_users_config_directory() {
    if config_subprocess("unit_tests_never_resolve_the_users_config_directory", &[]) {
        return;
    }
    let directory = crate::config::directory();
    assert!(
        directory.starts_with(std::env::temp_dir()),
        "a test resolved River Pilot's config directory to {}, outside the temp dir",
        directory.display()
    );
}

/// The settings a test process reads are its own: a folder it made
/// (`test_process::OWN_SETTINGS`), never one another process left. A test
/// build fell back to a folder named by its pid, which nothing removed, so a
/// process given an earlier one's pid read what that one left. A child of
/// this test is started with stale settings planted where that folder would
/// be, its own pid's, written between its fork and its exec, before it
/// starts: it reads none of them, and its own folder is gone once it exits.
/// The child has a temp directory of this test's, so nothing it plants or
/// leaves meets another process's.
#[test]
fn a_test_process_reads_settings_of_its_own_never_a_folder_an_earlier_one_left() {
    use std::os::unix::{ffi::OsStrExt, process::CommandExt};
    const NAME: &str =
        "config_tests::a_test_process_reads_settings_of_its_own_never_a_folder_an_earlier_one_left";
    const CHILD: &str = "RIVER_PILOT_TEST_OWN_SETTINGS_CHILD";
    const STALE: &str = "stale-model-an-earlier-process-left";
    let own = crate::test_process::OWN_SETTINGS.get();
    let directory = crate::config::directory();
    let pid_folder = std::env::temp_dir().join(format!(
        "river-pilot-core-test-config-{}",
        std::process::id()
    ));
    if std::env::var_os(CHILD).is_some() {
        println!("own settings: {}", directory.display());
        let config = load(&crate::config::file()).unwrap();
        assert_ne!(
            config.default_model,
            STALE,
            "it read the settings an earlier process left at {}",
            pid_folder.display()
        );
        assert_eq!(Some(&directory), own, "its settings are not its own");
        assert_ne!(directory, pid_folder, "its settings are named by its pid");
        return;
    }
    assert_eq!(
        Some(&directory),
        own,
        "this process's settings are not its own"
    );
    assert_ne!(
        directory, pid_folder,
        "this process's settings are named by its pid"
    );

    let temp = tempfile::tempdir().unwrap();
    let mut prefix = temp
        .path()
        .join("river-pilot-core-test-config-")
        .as_os_str()
        .as_bytes()
        .to_vec();
    // Room for the child's pid and "/config.toml", taken before the fork.
    prefix.reserve(64);
    let settings = format!("defaultModel = \"{STALE}\"\n").into_bytes();
    let mut command = Command::new(std::env::current_exe().unwrap());
    river_pilot_harness::fixture::without_profile(&mut command);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("RIVER_PILOT_CONFIG_") {
            command.env_remove(key);
        }
    }
    command
        .args([NAME, "--exact", "--nocapture"])
        .env_remove("RIVER_PILOT_TEST_CONFIG_CASE")
        .env(CHILD, "1")
        .env("TMPDIR", temp.path());
    // SAFETY: the hook runs in the child between its fork and its exec, and
    // calls only getpid(2), mkdir(2), open(2), write(2) and close(2), which
    // are async-signal-safe, on memory allocated before the fork.
    unsafe {
        command.pre_exec(move || plant_at_own_pid(&mut prefix, &settings));
    }
    let child = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let planted = temp
        .path()
        .join(format!("river-pilot-core-test-config-{}", child.id()));
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        planted.join("config.toml").exists(),
        "the stale settings were not planted at {}",
        planted.display()
    );
    let used = stdout
        .lines()
        .find_map(|line| line.strip_prefix("own settings: "))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| panic!("the child named no settings folder: {stdout}"));
    assert!(used.starts_with(temp.path()), "{}", used.display());
    assert_ne!(used, planted);
    assert!(
        !used.exists(),
        "the child left its settings folder {} behind",
        used.display()
    );
}

/// In a child between its fork and its exec: makes the folder
/// `<prefix><its pid>` and writes `settings` into its `config.toml`, as an
/// earlier process given the same pid would have left them. Only
/// async-signal-safe calls, and no allocation: `prefix` has room enough.
fn plant_at_own_pid(prefix: &mut Vec<u8>, settings: &[u8]) -> std::io::Result<()> {
    // The pid's digits and "/config.toml" and the NUL, in room reserved
    // before the fork: `extend_from_slice` then never allocates.
    const FILE: &[u8] = b"/config.toml\0";
    if prefix.capacity() - prefix.len() < 20 + FILE.len() {
        return Err(std::io::Error::from_raw_os_error(libc::ENAMETOOLONG));
    }
    // SAFETY: getpid(2) takes no memory and cannot fail.
    let mut pid = u32::try_from(unsafe { libc::getpid() }).unwrap_or(0);
    let mut digits = [0u8; 10];
    let mut start = digits.len();
    loop {
        start -= 1;
        digits[start] = b'0' + u8::try_from(pid % 10).unwrap_or(0);
        pid /= 10;
        if pid == 0 {
            break;
        }
    }
    prefix.extend_from_slice(&digits[start..]);
    let folder_end = prefix.len();
    prefix.push(0);
    // SAFETY: `prefix` is NUL-terminated here.
    if unsafe { libc::mkdir(prefix.as_ptr().cast(), 0o700) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    prefix.truncate(folder_end);
    prefix.extend_from_slice(FILE);
    // SAFETY: `prefix` is NUL-terminated by `FILE`.
    let fd = unsafe {
        libc::open(
            prefix.as_ptr().cast(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` was just opened for writing; `settings` is valid for its
    // length.
    let written = unsafe { libc::write(fd, settings.as_ptr().cast(), settings.len()) };
    // SAFETY: `fd` is this hook's, closed once.
    unsafe { libc::close(fd) };
    if usize::try_from(written).ok() != Some(settings.len()) {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[test]
fn the_web_search_mode_lives_apart_from_the_serper_limits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mode_file = dir.path().join("web-search-mode.toml");
    let limits_file = dir.path().join("web-search.toml");
    fs_err::write(&path, "defaultModel = \"gpt-5.5\"\n").unwrap();
    let loaded = load(&path).unwrap().web_search_mode;
    assert_eq!(loaded.mode, None, "no saved mode: the key decides");
    assert!(loaded.serper_fallback);
    assert_eq!(
        loaded.hosted.anthropic_direct_models,
        vec!["claude-opus-5-5"]
    );

    let config = patch_file(
        &path,
        json!({"webSearchMode": {"mode": "hosted", "hosted": {"allowedDomains": ["rust-lang.org"]}}}),
    )
    .unwrap();
    assert_eq!(
        config.web_search_mode.mode,
        Some(crate::config::SearchMode::Hosted)
    );
    assert_eq!(
        fs_err::read_to_string(&path).unwrap(),
        "defaultModel = \"gpt-5.5\"\n"
    );
    assert!(!limits_file.exists(), "the Serper limits file is untouched");
    assert!(
        fs_err::read_to_string(&mode_file)
            .unwrap()
            .contains("mode = \"hosted\"")
    );
    let reloaded = load(&path).unwrap().web_search_mode;
    assert_eq!(reloaded.hosted.allowed_domains, vec!["rust-lang.org"]);
    assert_eq!(reloaded.hosted.max_uses, 5);

    let error = format!(
        "{:#}",
        patch_file(
            &path,
            json!({"webSearchMode": {"hosted": {"blockedDomains": ["example.com"]}}})
        )
        .unwrap_err()
    );
    assert!(error.contains("not both"), "{error}");
    assert!(
        load(&path)
            .unwrap()
            .web_search_mode
            .hosted
            .blocked_domains
            .is_empty()
    );
    assert!(patch_file(&path, json!({"webSearchMode": {"mode": "bing"}})).is_err());
    fs_err::write(&mode_file, "mode = 3\n").unwrap();
    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("web-search-mode.toml"), "{error}");
}

#[test]
fn worktree_cleanup_lives_in_its_own_file_is_off_by_default_and_patches_merge() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(&path, "").unwrap();
    let config = crate::config::load(&path).unwrap();
    assert_eq!(
        config.worktree_cleanup,
        crate::config::WorktreeCleanup::default()
    );
    assert!(!config.worktree_cleanup.merged);
    assert_eq!(config.worktree_cleanup.after_hours, 24);
    patch_file(&path, json!({"worktreeCleanup": {"merged": true}})).unwrap();
    let config = patch_file(&path, json!({"worktreeCleanup": {"keep": "anyLocalFiles"}})).unwrap();
    assert!(
        config.worktree_cleanup.merged,
        "a later patch keeps the earlier one"
    );
    assert_eq!(
        config.worktree_cleanup.keep,
        crate::config::KeepWorktrees::AnyLocalFiles
    );
    assert!(dir.path().join("worktree-cleanup.toml").exists());
    assert!(
        !fs_err::read_to_string(&path)
            .unwrap()
            .contains("worktreeCleanup"),
        "older builds reject unknown keys in config.toml"
    );
    assert!(
        patch_file(&path, json!({"worktreeCleanup": {"afterHours": -1}})).is_err(),
        "a wait below zero is refused"
    );
}

#[test]
fn phones_live_in_their_own_file_are_off_by_default_and_patches_merge() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(&path, "").unwrap();
    let config = crate::config::load(&path).unwrap();
    assert_eq!(config.phones, crate::config::Phones::default());
    assert!(!config.phones.enabled, "nothing listens by default");
    assert_eq!(config.phones.address, "");
    assert_eq!(config.phones.port, 8722);
    patch_file(
        &path,
        json!({"phones": {"address": "ada-mac.tail1234.ts.net"}}),
    )
    .unwrap();
    let config = patch_file(&path, json!({"phones": {"enabled": true}})).unwrap();
    assert!(config.phones.enabled);
    assert_eq!(
        config.phones.address, "ada-mac.tail1234.ts.net",
        "a later patch keeps the earlier one"
    );
    assert!(dir.path().join("phones.toml").exists());
    assert!(
        !fs_err::read_to_string(&path).unwrap().contains("phones"),
        "older builds reject unknown keys in config.toml"
    );
    assert!(
        patch_file(&path, json!({"phones": {"port": 70000}})).is_err(),
        "a port past 65535 is refused"
    );
    assert!(
        patch_file(&path, json!({"phones": {"relay": "wss://x"}})).is_err(),
        "an unknown key is refused"
    );
    assert_eq!(
        crate::config::load(&path).unwrap().phones.port,
        8722,
        "a refused patch changes nothing"
    );
}

/// Automatic updates are on until the user turns them off, in their own
/// file, which the app's update loop and the installer read.
#[test]
fn automatic_updates_are_on_until_turned_off_in_their_own_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(&path, "").unwrap();
    let config = crate::config::load(&path).unwrap();
    assert!(config.updates.automatic);
    assert_eq!(
        config.for_clients().unwrap()["updates"],
        json!({"automatic": true, "asked": false})
    );
    let config = patch_file(&path, json!({"updates": {"automatic": false}})).unwrap();
    assert!(!config.updates.automatic);
    assert!(
        !config.updates.asked,
        "Settings changes it without the card"
    );
    let config = patch_file(&path, json!({"updates": {"asked": true}})).unwrap();
    assert!(config.updates.asked && !config.updates.automatic);
    assert!(dir.path().join("updates.toml").exists());
    assert!(
        !fs_err::read_to_string(&path).unwrap().contains("updates"),
        "older builds reject unknown keys in config.toml"
    );
    assert!(patch_file(&path, json!({"updates": {"automatic": "no"}})).is_err());
    // A damaged file never turns checks back on, and the config still loads.
    fs_err::write(dir.path().join("updates.toml"), "automatik = true\n").unwrap();
    assert!(!crate::config::load(&path).unwrap().updates.automatic);
    // And Settings can still change it.
    let config = patch_file(&path, json!({"updates": {"automatic": true}})).unwrap();
    assert!(config.updates.automatic);
}

const SECRET: &str = "test-secret-123";

/// A provider entry as a client writes it back, with `credential` as given.
fn keyed(base_url: &str, credential: &str) -> serde_json::Value {
    json!({"id": "keyed", "api": "chat", "baseUrl": base_url, "credential": credential})
}

#[test]
fn a_save_keeps_a_stored_token_unless_it_names_a_new_one() {
    // Keys saved in memory: the system store is the real login Keychain on
    // macOS. `api_keys::tests::the_system_store_keeps_a_saved_key` covers it.
    let secrets = crate::api_keys::MemorySecrets::default();
    let patch_file = |path: &std::path::Path, patch: serde_json::Value| {
        crate::config::patch_file_keeping_keys_in(&secrets, path, patch)
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(
        &path,
        format!(
            "[[providers]]\nid = \"keyed\"\napi = \"chat\"\nbaseUrl = \"https://api.example/v1\"\ncredential = \"token:{SECRET}\"\n"
        ),
    )
    .unwrap();
    let token =
        |config: &Config| config.providers[0].credential == Credential::Token(SECRET.to_owned());

    let config = patch_file(&path, json!({"defaultEffort": "low"})).unwrap();
    assert!(token(&config), "a save of another field kept the key");

    let config = patch_file(
        &path,
        json!({"providers": [{"tokenId": "0123", "id": "keyed", "api": "chat", "baseUrl": "https://other.example/v1", "credential": "token"}]}),
    )
    .unwrap();
    assert!(
        token(&config),
        "writing back what a client was shown kept the key"
    );
    assert_eq!(config.providers[0].base_url, "https://other.example/v1");
    assert!(token(&load(&path).unwrap()));

    let config = patch_file(
        &path,
        json!({"providers": [keyed("https://api.example/v1", "token:test-secret-456")]}),
    )
    .unwrap();
    let Credential::Session(account) = &config.providers[0].credential else {
        panic!("pasted key was not replaced with a session handle");
    };
    assert_eq!(
        account,
        &crate::api_keys::account_for(&path, "keyed"),
        "the handle is deterministic for this profile and provider"
    );
    let written = fs_err::read_to_string(&path).unwrap();
    assert!(!written.contains(SECRET));
    assert!(!written.contains("test-secret-456"));
    assert!(written.contains(&format!("credential = \"session:{account}\"")));
    use crate::api_keys::Secrets;
    assert_eq!(
        secrets.read(account).unwrap(),
        "test-secret-456",
        "the pasted key is in the store"
    );

    // A provider the file never stored a key for cannot be written back as
    // a stored one.
    let error = patch_file(
        &path,
        json!({"providers": [keyed("https://api.example/v1", "token"), {"id": "other", "api": "chat", "baseUrl": "https://x.example", "credential": "token"}]}),
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("invalid credential"),
        "{error:#}"
    );
}

#[test]
fn a_config_error_never_quotes_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for (text, names) in [
        (
            format!("[[providers]]\nid = \"a\"\ncredential = \"token:{SECRET}\"\nbaseUrl = \n"),
            "config.toml:4",
        ),
        (
            format!(
                "[[providers]]\nid = \"a\"\napi = \"chat\"\nbaseUrl = \"https://x.example\"\ncredential = \"tokn:{SECRET}\"\n"
            ),
            "invalid credential, expected `none`",
        ),
    ] {
        fs_err::write(&path, &text).unwrap();
        for error in [
            load(&path).unwrap_err(),
            patch_file(&path, json!({})).unwrap_err(),
        ] {
            let error = format!("{error:#}");
            assert!(!error.contains(SECRET) && error.contains(names), "{error}");
        }
    }
}

#[derive(Default)]
struct ConfigPayloads(parking_lot::Mutex<Vec<serde_json::Value>>);

impl crate::app::Events for ConfigPayloads {
    fn emit(&self, name: &str, payload: serde_json::Value) -> anyhow::Result<()> {
        if name == "river-pilot-config" {
            self.0.lock().push(payload);
        }
        Ok(())
    }
}

#[test]
fn the_config_event_says_a_token_is_set_without_its_value() {
    let dir = tempfile::tempdir().unwrap();
    let directory = fs_err::canonicalize(dir.path()).unwrap();
    if config_subprocess(
        "the_config_event_says_a_token_is_set_without_its_value",
        &[("RIVER_PILOT_CONFIG_DIR", directory.as_os_str())],
    ) {
        return;
    }
    let directory = crate::config::directory();
    fs_err::write(
        directory.join("config.toml"),
        format!(
            "[[providers]]\nid = \"keyed\"\napi = \"messages\"\nbaseUrl = \"https://api.example/v1\"\ncredential = \"token:{SECRET}\"\n\n\
             [remoteControl.daemons.vm]\nhostId = \"host-1\"\ntoken = \"{SECRET}\"\n\n\
             [models.\"claude-x\"]\ncontextWindows = [200000, 1000000]\n\
             windows.1000000.header = \"x-api-key: {SECRET}\"\n"
        ),
    )
    .unwrap();
    let store = directory.join("store");
    fs_err::create_dir_all(&store).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let events = Arc::new(ConfigPayloads::default());
    let core = crate::app::Core::new(
        Arc::new(
            crate::app::State::new(
                crate::app::Install {
                    root: store.clone(),
                    resource_dir: store.clone(),
                    system_config_dir: store.clone(),
                    version: "test".into(),
                },
                crate::store::Store::open(&store).unwrap(),
                Config::default(),
                None,
            )
            .unwrap(),
        ),
        events.clone(),
        Arc::new(crate::app::NoopPlatform),
    );
    crate::config::reload(&core);

    let config = core.state.config.lock().clone();
    assert_eq!(
        config.providers[0].credential,
        Credential::Token(SECRET.to_owned())
    );
    let payloads = events.0.lock();
    let [payload] = payloads.as_slice() else {
        panic!(
            "expected one river-pilot-config event, got {}",
            payloads.len()
        );
    };
    assert!(
        !payload.to_string().contains(SECRET),
        "the river-pilot-config event carries a secret"
    );
    assert_eq!(payload["providers"][0]["credential"], "token");
    assert!(payload["providers"][0]["tokenId"].is_string());
    assert_eq!(
        payload["models"]["claude-x"]["windows"]["1000000"]["header"],
        "set"
    );
    assert!(
        payload.get("remoteControl").is_none(),
        "an older build's relay settings load but are never sent: {payload}"
    );
}

/// A server listing `model` at `/v1/models` for every request; its base URL.
async fn listing_server(model: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buffer = [0; 4096];
                while !request.windows(4).any(|part| part == b"\r\n\r\n") {
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(count) => request.extend_from_slice(&buffer[..count]),
                    }
                }
                let body = json!({"data": [{"id": model, "owned_by": "x"}]}).to_string();
                let _ = socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    url
}

/// A core over the config file in this process's config folder, with its
/// store beside it.
fn core_over_the_file() -> crate::app::Core {
    let directory = crate::config::directory();
    let config = load(&directory.join("config.toml")).unwrap();
    let store = directory.join("store");
    fs_err::create_dir_all(&store).unwrap();
    crate::app::Core::new(
        Arc::new(
            crate::app::State::new(
                crate::app::Install {
                    root: store.clone(),
                    resource_dir: store.clone(),
                    system_config_dir: store.clone(),
                    version: "test".into(),
                },
                crate::store::Store::open(&store).unwrap(),
                config,
                None,
            )
            .unwrap(),
        ),
        Arc::new(ConfigPayloads::default()),
        Arc::new(crate::app::NoopPlatform),
    )
}

async fn dismiss_welcome(core: &crate::app::Core) {
    crate::session::handle(
        core,
        crate::action::Actor::User,
        crate::session::Request::Backend {
            method: "dismiss_welcome".into(),
            params: json!({}),
        },
    )
    .await
    .unwrap();
}

#[test]
fn an_older_build_s_config_loads_and_keeps_the_default_it_names() {
    let dir = tempfile::tempdir().unwrap();
    let directory = fs_err::canonicalize(dir.path()).unwrap();
    if config_subprocess(
        "an_older_build_s_config_loads_and_keeps_the_default_it_names",
        &[("RIVER_PILOT_CONFIG_DIR", directory.as_os_str())],
    ) {
        return;
    }
    let directory = crate::config::directory();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let served = runtime.block_on(listing_server("served-model"));
    // As an older build wrote it: a bare default model, its model endpoint
    // tables, its relay settings and Team agents, and the providers set up
    // since.
    let file = format!(
        "defaultModel = \"claude-opus-5-5\"\n\n\
         [anthropic]\nauth = \"env:ANTHROPIC_API_KEY\"\n\n\
         [remoteControl]\nenabled = true\nrelay = \"https://relay.example\"\n\n\
         [team]\nenabled = false\n\n\
         [[providers]]\nid = \"served\"\napi = \"chat\"\nbaseUrl = \"{served}\"\ncredential = \"none\"\n"
    );
    let path = directory.join("config.toml");
    fs_err::write(&path, &file).unwrap();
    let config = load(&path).unwrap();
    assert_eq!(config.default_model, "claude-opus-5-5");
    assert_eq!(config.providers[0].id, "served");
    let core = core_over_the_file();
    // Nothing serves it yet: new threads take a model that is served, and
    // finishing first run leaves the file as it is, so the default applies
    // again once a provider serves it.
    assert_eq!(
        runtime.block_on(
            core.state
                .catalog
                .served_default(&config, crate::providers::Asking::List)
        ),
        "served/served-model"
    );
    runtime.block_on(dismiss_welcome(&core));
    assert_eq!(fs_err::read_to_string(&path).unwrap(), file);
    assert_eq!(core.state.config.lock().default_model, "claude-opus-5-5");
}

#[test]
fn finishing_first_run_saves_no_default_model() {
    let dir = tempfile::tempdir().unwrap();
    let directory = fs_err::canonicalize(dir.path()).unwrap();
    if config_subprocess(
        "finishing_first_run_saves_no_default_model",
        &[("RIVER_PILOT_CONFIG_DIR", directory.as_os_str())],
    ) {
        return;
    }
    let directory = crate::config::directory();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let served = runtime.block_on(listing_server("served-model"));
    // A provider that does not serve the built-in default, and no default
    // of the user's.
    let file = format!(
        "[[providers]]\nid = \"served\"\napi = \"chat\"\nbaseUrl = \"{served}\"\ncredential = \"none\"\n"
    );
    let path = directory.join("config.toml");
    fs_err::write(&path, &file).unwrap();
    let core = core_over_the_file();
    // The fallback new threads take is never saved: only a model the user
    // picks is, so the built-in default applies once a provider serves it.
    runtime.block_on(dismiss_welcome(&core));
    assert_eq!(fs_err::read_to_string(&path).unwrap(), file);
    let config = core.state.config.lock().clone();
    assert_eq!(config.default_model, Config::default().default_model);
    assert_eq!(
        runtime.block_on(
            core.state
                .catalog
                .served_default(&config, crate::providers::Asking::List)
        ),
        "served/served-model"
    );
}

// Review #282 v17: telemetry.toml has one writer, which checks
// what it read is still there as it writes, and an off is recorded, and
// kept, whatever the file holds.

// ---- Reproductions of what review found, named for what they pin ----

// Adversarial tests of the config watcher's design. Every test here asserts
// the behaviour the design promises: a failure is a defect found.

/// Runs this test binary's `test` alone in a child with `environment`, and
/// returns its output, whatever its status (a stack overflow aborts it).
fn resolving_child(test: &str, environment: &[(&str, &OsStr)]) -> std::process::Output {
    let mut command = Command::new(std::env::current_exe().unwrap());
    river_pilot_harness::fixture::without_profile(&mut command);
    command
        .args([&format!("config_tests::{test}"), "--exact", "--nocapture"])
        .envs(environment.iter().copied())
        .output()
        .unwrap()
}

/// The lines of a child's stderr worth quoting.
fn resolving_excerpt(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter(|line| {
            line.contains("overflow")
                || line.contains("fatal")
                || line.contains("resolved ")
                || line.contains("panicked")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// In the child: resolves the settings of the config file in
/// `RIVER_PILOT_TEST_RESOLVE`, after loading them as the daemon does first.
fn resolve_in_child() -> bool {
    let Some(folder) = std::env::var_os("RIVER_PILOT_TEST_RESOLVE") else {
        return false;
    };
    let path = std::path::PathBuf::from(folder).join("config.toml");
    let loaded = crate::config::load(&path);
    eprintln!(
        "load: {:?}",
        loaded.as_ref().map(|_| ()).map_err(|e| format!("{e:#}"))
    );
    let resolved = crate::config::WatchedSettings::beside(&path);
    eprintln!("resolved {} folders", resolved.folders().len());
    true
}

/// A settings file whose link leads through a link into itself (`a` -> `a/x`):
/// the system says ELOOP; resolving the settings must end too.
#[test]
fn a_settings_link_through_a_link_into_itself_is_resolved_without_a_crash() {
    if resolve_in_child() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    std::os::unix::fs::symlink("a/x", settings.join("a")).unwrap();
    std::os::unix::fs::symlink("a/y", settings.join("memory.toml")).unwrap();
    let output = resolving_child(
        "a_settings_link_through_a_link_into_itself_is_resolved_without_a_crash",
        &[("RIVER_PILOT_TEST_RESOLVE", settings.as_os_str())],
    );
    assert!(
        output.status.success(),
        "resolving the settings did not end: {:?}\n{}",
        output.status,
        resolving_excerpt(&output)
    );
}

/// Two links that lead through each other (`a` -> `b/c`, `b` -> `a`).
#[test]
fn a_settings_link_through_two_links_into_each_other_is_resolved_without_a_crash() {
    if resolve_in_child() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    std::os::unix::fs::symlink("b/c", settings.join("a")).unwrap();
    std::os::unix::fs::symlink("a", settings.join("b")).unwrap();
    std::os::unix::fs::symlink("a/y", settings.join("memory.toml")).unwrap();
    let output = resolving_child(
        "a_settings_link_through_two_links_into_each_other_is_resolved_without_a_crash",
        &[("RIVER_PILOT_TEST_RESOLVE", settings.as_os_str())],
    );
    assert!(
        output.status.success(),
        "resolving the settings did not end: {:?}\n{}",
        output.status,
        resolving_excerpt(&output)
    );
}

/// The settings folder is a link into itself (`.config/river-pilot` ->
/// `river-pilot/x`), as `ln -sfn river-pilot/x ~/.config/river-pilot` makes.
#[test]
fn a_settings_folder_link_into_itself_is_resolved_without_a_crash() {
    if resolve_in_child() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join(".config");
    fs_err::create_dir_all(&config).unwrap();
    std::os::unix::fs::symlink("river-pilot/x", config.join("river-pilot")).unwrap();
    let output = resolving_child(
        "a_settings_folder_link_into_itself_is_resolved_without_a_crash",
        &[(
            "RIVER_PILOT_TEST_RESOLVE",
            config.join("river-pilot").as_os_str(),
        )],
    );
    assert!(
        output.status.success(),
        "resolving the settings did not end: {:?}\n{}",
        output.status,
        resolving_excerpt(&output)
    );
}

/// The real watcher (Linux): an edit of config.toml whose event is handled
/// while the folder above the settings folder cannot be searched (its event
/// path does not resolve, so it is ignored), and that folder's permission
/// restored after: the restore asks for a pass (`Handled::Moved`), which finds
/// the watcher where the settings lead and returns `Unchanged` without a
/// reload. The follower is held off by holding the watcher, so the pass runs
/// after the restore; the backend's barrier orders the handler.
#[cfg(target_os = "linux")]
#[test]
fn the_config_watcher_applies_an_edit_handled_while_a_folder_above_could_not_be_searched() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("dot/river-pilot");
    if config_subprocess(
        "the_config_watcher_applies_an_edit_handled_while_a_folder_above_could_not_be_searched",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let above = settings.parent().unwrap().to_path_buf();
    fs_err::create_dir_all(&settings).unwrap();
    let path = settings.join("config.toml");
    fs_err::write(&path, font_size(12.0)).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, _heard) = watching_core(root.path());
    let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    {
        let mut slot = core.state.watcher.lock();
        let watcher = slot.as_mut().unwrap();
        fs_err::set_permissions(&above, std::fs::Permissions::from_mode(0o600)).unwrap();
        file.set_len(0).unwrap();
        file.write_all(font_size(30.0).as_bytes()).unwrap();
        file.sync_all().unwrap();
        watcher.drain();
        fs_err::set_permissions(&above, std::fs::Permissions::from_mode(0o755)).unwrap();
        watcher.drain();
    }
    settle(&core);
    let applied = core.state.config.lock().editor.font_size;
    let on_disk = load(&path).unwrap().editor.font_size;
    core.state.watcher.lock().take();
    assert_eq!(
        applied, on_disk,
        "an edit handled while a folder above could not be searched was never applied"
    );
}

/// The sequence test's double: the file a linked setting ends at is edited,
/// and its event handled while a link on its way is made again (`rm`, `ln`,
/// as a dotfile manager re-links): the handler finds the settings leading
/// elsewhere (`Moved`); the pass, after the link is back, finds them where
/// they led (`Unchanged`) and reloads nothing; the re-link's own events are a
/// folder's alone on kqueue (`Ignored`), by name on inotify (`Reloaded`).
fn edit_during_relink(test: &str, model: Model) {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("home/.config/river-pilot");
    if config_subprocess(test, &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())]) {
        return;
    }
    let config = crate::config::file();
    let home = crate::config::directory()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (sent, _heard) = mpsc::channel();
    let core =
        crate::session_tests::core_with(root.path(), Arc::new(SettingsBroadcasts(sent))).unwrap();
    make_layout(&home);
    *core.state.config.lock() = crate::config::load(&config).unwrap();
    let fs = std::cell::RefCell::new(FakeBackend::new(model));
    let watching = parking_lot::Mutex::new(crate::config::Watching::new(
        crate::config::WatchedSettings::beside(&config),
    ));
    let asked = std::cell::Cell::new(true);
    let settle = || {
        while asked.replace(false) {
            let (pass, _) =
                crate::config::reconcile_backend(&mut *fs.borrow_mut(), &config, &watching);
            eprintln!("pass {pass:?}");
            if pass == crate::config::Pass::Again {
                asked.set(true);
            }
            crate::config::after_pass(&core, pass, &watching);
        }
    };
    let hand = |reported: Vec<Reported>| {
        for reported in reported {
            let events = fs.borrow_mut().read(reported);
            for event in &events {
                crate::config::seen(&core, &watching, &|| asked.set(true), event);
            }
        }
    };
    let deliver = || loop {
        let reported = std::mem::take(&mut fs.borrow_mut().queue);
        if reported.is_empty() {
            settle();
            if fs.borrow().queue.is_empty() {
                return;
            }
            continue;
        }
        hand(reported);
        settle();
    };
    deliver();
    assert!(core.state.config.lock().memory.enabled);
    let end = home.join("values/on.toml");
    let link = home.join("links/l");
    fs.borrow_mut().write(&end, "enabled = false\n");
    let edit = std::mem::take(&mut fs.borrow_mut().queue);
    fs.borrow_mut().remove_entry(&link);
    hand(edit);
    fs.borrow_mut().symlink("../values/on.toml", &link);
    settle();
    deliver();
    assert_eq!(
        applied(&core.state.config.lock()),
        applied(&crate::config::load(&config).unwrap()),
        "{model:?}: an edit handled while a link on its way was made again was never applied"
    );
}

#[test]
fn the_config_watcher_applies_an_edit_handled_during_a_relink_on_inotify() {
    edit_during_relink(
        "the_config_watcher_applies_an_edit_handled_during_a_relink_on_inotify",
        Model::Inotify,
    );
}

#[test]
fn the_config_watcher_applies_an_edit_handled_during_a_relink_on_kqueue() {
    edit_during_relink(
        "the_config_watcher_applies_an_edit_handled_during_a_relink_on_kqueue",
        Model::Mac,
    );
}

/// The sequence tests' count, as the PR states it: 2,600 sequences in the
/// four (25 steps, each alone and each pair).
#[test]
fn the_sequence_tests_run_the_sequences_the_pr_counts() {
    let steps = watcher_steps().len();
    let per_test = steps + steps * steps;
    assert_eq!(
        4 * per_test,
        2600,
        "{steps} steps: {per_test} sequences a test, {} in the four",
        4 * per_test
    );
}

/// A watch the system ends (inotify's `IN_IGNORED`, which the backend's
/// reader takes back before it hands the event over) while a pass is past
/// the backend's `holds` check of that folder and has not written its record
/// back: the event's `note_ended` takes the folder out of the record the pass
/// then overwrites. Recorded must be what is held after every pass.
#[test]
fn the_config_watcher_does_not_record_a_watch_ended_while_a_pass_records_its_watches() {
    use crate::config::{Backend, FolderId, WatchFor};
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    let dir = tempfile::tempdir().unwrap();
    let base = fs_err::canonicalize(dir.path()).unwrap();
    let settings = base.join("s");
    if config_subprocess(
        "the_config_watcher_does_not_record_a_watch_ended_while_a_pass_records_its_watches",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = fs_err::canonicalize(crate::config::directory().parent().unwrap())
        .unwrap()
        .join("s");
    let base = settings.parent().unwrap().to_path_buf();
    fs_err::create_dir_all(&settings).unwrap();
    fs_err::create_dir_all(base.join("x")).unwrap();
    fs_err::write(base.join("x/memory.toml"), "enabled = true\n").unwrap();
    std::os::unix::fs::symlink("../x/memory.toml", settings.join("memory.toml")).unwrap();
    let path = settings.join("config.toml");
    fs_err::write(&path, "").unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let (_root, core) = crate::session_tests::core().unwrap();
    let watching = parking_lot::Mutex::new(crate::config::Watching::new(
        crate::config::WatchedSettings::beside(&path),
    ));
    let asked = std::cell::Cell::new(false);
    struct Racing<'a> {
        held: RefCell<BTreeMap<PathBuf, FolderId>>,
        victim: PathBuf,
        trigger: PathBuf,
        armed: std::cell::Cell<bool>,
        end: Box<dyn Fn(&Path) + 'a>,
    }
    impl Backend for Racing<'_> {
        fn add(&mut self, folder: &Path, _: WatchFor) -> std::io::Result<Option<FolderId>> {
            let id = crate::config::folder_id(folder).ok_or(std::io::ErrorKind::NotFound)?;
            self.held.borrow_mut().insert(folder.to_path_buf(), id);
            Ok(Some(id))
        }
        fn remove(&mut self, folder: &Path, _: WatchFor) {
            self.held.borrow_mut().remove(folder);
        }
        fn made(&mut self) -> notify::Result<()> {
            Ok(())
        }
        fn holds(&self, folder: &Path, _: WatchFor) -> bool {
            let holds = self.held.borrow().contains_key(folder);
            // The system ends the victim's watch now, after the pass checked
            // it, and the backend's thread hands the event over.
            if folder == self.trigger && self.armed.replace(false) {
                self.held.borrow_mut().remove(&self.victim);
                (self.end)(&self.victim);
            }
            holds
        }
    }
    let mut backend = Racing {
        held: RefCell::new(BTreeMap::new()),
        victim: settings.clone(),
        trigger: base.join("x"),
        armed: std::cell::Cell::new(true),
        end: Box::new(|folder: &Path| {
            let ended =
                notify::Event::new(notify::EventKind::Remove(notify::event::RemoveKind::Other))
                    .add_path(folder.to_path_buf());
            crate::config::seen(&core, &watching, &|| asked.set(true), &ended);
        }),
    };
    let (first, _) = crate::config::reconcile_backend(&mut backend, &path, &watching);
    let recorded: Vec<PathBuf> = watching.lock().installed().keys().cloned().collect();
    let held: Vec<PathBuf> = backend.held.borrow().keys().cloned().collect();
    let (second, _) = crate::config::reconcile_backend(&mut backend, &path, &watching);
    let healed = watching
        .lock()
        .installed()
        .keys()
        .cloned()
        .collect::<Vec<_>>()
        == backend.held.borrow().keys().cloned().collect::<Vec<_>>();
    eprintln!(
        "first pass {first:?}, asked again {}, second pass {second:?}, healed by it {healed}",
        asked.get()
    );
    assert_eq!(
        recorded,
        held,
        "recorded is not held after the pass the watch ended during (asked again: {}, healed by the next pass: {healed})",
        asked.get()
    );
}

/// The settings folder link leads through another link in the middle of its
/// target (`.config/river-pilot` -> `../x/river-pilot`, `x` -> `dot`), in a folder the
/// watcher watches already (the one `.config` is in). `x` repointed at
/// another folder moves the settings there: they must apply, and a later
/// edit there must be noticed.
#[test]
fn the_config_watcher_follows_a_link_in_the_middle_of_a_link_s_target() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("home/.config/river-pilot");
    if config_subprocess(
        "the_config_watcher_follows_a_link_in_the_middle_of_a_link_s_target",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let home = settings.parent().unwrap().parent().unwrap().to_path_buf();
    fs_err::create_dir_all(home.join(".config")).unwrap();
    for (tree, size) in [("dot", 12.0), ("dot.other", 14.0)] {
        fs_err::create_dir_all(home.join(tree).join("river-pilot")).unwrap();
        fs_err::write(
            home.join(tree).join("river-pilot/config.toml"),
            font_size(size),
        )
        .unwrap();
    }
    std::os::unix::fs::symlink("dot", home.join("x")).unwrap();
    std::os::unix::fs::symlink("../x/river-pilot", &settings).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    assert_eq!(core.state.config.lock().editor.font_size, 12.0);
    repoint(&home.join("x"), "dot.other");
    settle(&core);
    let after_repoint = core.state.config.lock().editor.font_size;
    save_by_rename(
        &home.join("dot.other/river-pilot/config.toml"),
        &font_size(19.0),
    );
    settle(&core);
    let after_edit = core.state.config.lock().editor.font_size;
    while heard.try_recv().is_ok() {}
    core.state.watcher.lock().take();
    assert_eq!(
        (after_repoint, after_edit),
        (14.0, 19.0),
        "the settings did not follow a link in the middle of the settings folder link's target"
    );
}

/// The real-backend sequence test's count, as the PR states it: 21 (19
/// steps alone and two pairs).
#[test]
fn the_real_backend_test_runs_the_sequences_the_pr_counts() {
    let singles = watcher_steps()
        .into_iter()
        .filter(|step| {
            !matches!(
                step,
                Step::SwapDuringAdd
                    | Step::AliasDuringAdd
                    | Step::FailAdd
                    | Step::FailMade
                    | Step::DropWatch
                    | Step::Overflow
            )
        })
        .count();
    assert_eq!(
        singles + 2,
        21,
        "{} sequences on the real backends",
        singles + 2
    );
}

// Sub-audit "model": what asks for a watch refused to be made again. The
// sequence test asks for a pass itself after a refused watch
// (`run_sequence`, "A watch refused is asked for again by the next pass,
// which any change asks for"); here only the watcher's own handler may.
#[test]
fn the_config_watcher_asks_again_for_a_watch_refused_for_a_while_on_the_next_change() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("home/.config/river-pilot");
    if config_subprocess(
        "the_config_watcher_asks_again_for_a_watch_refused_for_a_while_on_the_next_change",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let config = crate::config::file();
    let home = crate::config::directory()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (sent, _heard) = mpsc::channel();
    let core =
        crate::session_tests::core_with(root.path(), Arc::new(SettingsBroadcasts(sent))).unwrap();
    make_layout(&home);
    *core.state.config.lock() = crate::config::load(&config).unwrap();
    let fs = std::cell::RefCell::new(FakeBackend::new(Model::Inotify));
    let watching = parking_lot::Mutex::new(crate::config::Watching::new(
        crate::config::WatchedSettings::beside(&config),
    ));
    // The first watch made (the first folder, `home`) is refused.
    fs.borrow_mut().faults.add = true;
    let asked = std::cell::Cell::new(true);
    let settle = || {
        while asked.replace(false) {
            let (pass, _) =
                crate::config::reconcile_backend(&mut *fs.borrow_mut(), &config, &watching);
            if pass == crate::config::Pass::Again {
                asked.set(true);
            }
            crate::config::after_pass(&core, pass, &watching);
        }
    };
    settle();
    let refused = fs_err::canonicalize(&home).unwrap();
    assert!(
        !watching.lock().installed().contains_key(&refused),
        "precondition: the refused folder is not recorded"
    );
    // A change the watcher sees in a folder it watches: the config file saved.
    fs.borrow_mut()
        .save(&home.join("dot/river-pilot/config.toml"), &font_size(22.0));
    let queued = std::mem::take(&mut fs.borrow_mut().queue);
    for reported in queued {
        let events = fs.borrow_mut().read(reported);
        for event in &events {
            crate::config::seen(&core, &watching, &|| asked.set(true), event);
        }
    }
    settle();
    assert!(
        watching.lock().installed().contains_key(&refused),
        "the next change seen did not ask for the refused watch again"
    );
}

// ---- Config watcher regression tests ----

/// The applied memory setting and what its file says now.
fn linked_memory(core: &crate::app::Core) -> (bool, bool) {
    (
        core.state.config.lock().memory.enabled,
        crate::config::load(&crate::config::file())
            .unwrap()
            .memory
            .enabled,
    )
}

/// The layout: `home/.config/river-pilot` a real settings folder with
/// `memory.toml -> ../../links/m`, `links/m -> l`, `links/l -> ../values/on.toml`,
/// `links/n -> ../values/off.toml`. `links` holds only links (watched for its
/// names: kqueue on macOS).
fn linked_memory_layout(settings: &std::path::Path) -> std::path::PathBuf {
    let home = settings.parent().unwrap().parent().unwrap().to_path_buf();
    fs_err::create_dir_all(settings).unwrap();
    fs_err::create_dir_all(home.join("links")).unwrap();
    fs_err::create_dir_all(home.join("values")).unwrap();
    fs_err::write(home.join("values/on.toml"), "enabled = true\n").unwrap();
    fs_err::write(home.join("values/off.toml"), "enabled = false\n").unwrap();
    std::os::unix::fs::symlink("../values/on.toml", home.join("links/l")).unwrap();
    std::os::unix::fs::symlink("../values/off.toml", home.join("links/n")).unwrap();
    std::os::unix::fs::symlink("l", home.join("links/m")).unwrap();
    std::os::unix::fs::symlink("../../links/m", settings.join("memory.toml")).unwrap();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    home
}

/// macOS model (kqueue reports a names-only folder changed, no entry): a link
/// a settings file leads through is repointed (l -> n), moved back while the
/// pass that follows it moves the watcher (so that pass ends `Again`, without
/// a reload), and repointed again (-> n) before the next pass. The next pass
/// finds the settings leading where the last pass recorded and every folder
/// watched, so it is `Unchanged`, and reloads nothing: the settings applied
/// still come from `on.toml` while the file now says `off.toml`.
#[test]
fn the_config_watcher_applies_a_link_moved_back_during_a_pass_and_again_on_kqueue() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("home/.config/river-pilot");
    if config_subprocess(
        "the_config_watcher_applies_a_link_moved_back_during_a_pass_and_again_on_kqueue",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let config = crate::config::file();
    let home = linked_memory_layout(&crate::config::directory());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (sent, _heard) = mpsc::channel();
    let core =
        crate::session_tests::core_with(root.path(), Arc::new(SettingsBroadcasts(sent))).unwrap();
    *core.state.config.lock() = crate::config::load(&config).unwrap();
    let watching = parking_lot::Mutex::new(crate::config::Watching::new(
        crate::config::WatchedSettings::beside(&config),
    ));
    let mut fs = FakeBackend::new(Model::Mac);
    let mut passes = Vec::new();
    let settle = |fs: &mut FakeBackend, passes: &mut Vec<crate::config::Pass>| loop {
        let (pass, _) = crate::config::reconcile_backend(fs, &config, &watching);
        passes.push(pass);
        crate::config::after_pass(&core, pass, &watching);
        if pass != crate::config::Pass::Again {
            return pass;
        }
    };
    settle(&mut fs, &mut passes);
    assert_eq!(linked_memory(&core), (true, true), "the start");
    let links = fs_err::canonicalize(home.join("links")).unwrap();
    // kqueue: the folder changed, no entry named.
    let kqueue = notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Any))
        .add_path(links.clone());
    let asked = std::cell::Cell::new(false);
    // 1. m -> n.
    repoint(&home.join("links/m"), "n");
    crate::config::seen(&core, &watching, &|| asked.set(true), &kqueue);
    assert!(asked.replace(false), "the repointing asks for a pass");
    // 2. The pass that follows it: m moved back to l while it moves the
    // watcher, before it resolves the settings again.
    let m = home.join("links/m");
    let flipped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let (m, flipped) = (m.clone(), flipped.clone());
        on_following(move |step| {
            if matches!(step, crate::config::Following::Installed)
                && !flipped.swap(true, Ordering::SeqCst)
            {
                repoint(&m, "l");
            }
        });
    }
    let (first, _) = crate::config::reconcile_backend(&mut fs, &config, &watching);
    *crate::config::FOLLOWING.lock() = None;
    assert!(flipped.load(Ordering::SeqCst));
    assert_eq!(
        first,
        crate::config::Pass::Again,
        "the pass found the link moved"
    );
    crate::config::after_pass(&core, first, &watching);
    // kqueue reports that move (or coalesces it with the next).
    crate::config::seen(&core, &watching, &|| asked.set(true), &kqueue);
    // 3. m -> n again, before the pass `Again` asked for.
    repoint(&m, "n");
    crate::config::seen(&core, &watching, &|| asked.set(true), &kqueue);
    // The pass `Again` asked for, and any the events asked for.
    let mut later = Vec::new();
    let last = settle(&mut fs, &mut later);
    let (applied, file) = linked_memory(&core);
    assert_eq!(
        applied, file,
        "memory.toml now leads to off.toml, but the settings applied are still \
         on.toml's: passes after the `Again` one: {later:?} (last {last:?})"
    );
}

/// Linux, real backend: a folder the settings lead through that inotify
/// refuses for good (no read permission: `inotify_add_watch` needs it), here
/// the folder above a linked settings folder. Each edit of `config.toml`
/// then runs a pass that retries the watch, reports the refusal again
/// (`river-pilot-error`, or a Needs-you card: `river-pilot-notices`), and reloads a
/// second time. Counts both per edit.
#[cfg(target_os = "linux")]
#[test]
fn a_folder_refused_for_good_costs_an_edit_no_pass_and_no_error_again() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("home/.config/river-pilot");
    if config_subprocess(
        "a_folder_refused_for_good_costs_an_edit_no_pass_and_no_error_again",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let settings = crate::config::directory();
    let home = settings.parent().unwrap().parent().unwrap().to_path_buf();
    let shared = home.join("shared");
    let _writable = WritableOnDrop(home.clone());
    fs_err::create_dir_all(shared.join("river-pilot")).unwrap();
    fs_err::create_dir_all(home.join(".config")).unwrap();
    fs_err::write(shared.join("river-pilot/config.toml"), font_size(12.0)).unwrap();
    std::os::unix::fs::symlink(shared.join("river-pilot"), &settings).unwrap();
    // Searchable, not readable.
    fs_err::set_permissions(&shared, std::fs::Permissions::from_mode(0o311)).unwrap();
    struct Counting(mpsc::Sender<(String, serde_json::Value)>);
    impl crate::app::Events for Counting {
        fn emit(&self, name: &str, payload: serde_json::Value) -> anyhow::Result<()> {
            let _ = self.0.send((name.to_string(), payload));
            Ok(())
        }
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (sent, heard) = mpsc::channel();
    let core = crate::session_tests::core_with(root.path(), Arc::new(Counting(sent))).unwrap();
    *core.state.config.lock() = load(&crate::config::file()).unwrap();
    let started = crate::config::watch(&core);
    eprintln!("watch() returned: {started:?}");
    settle(&core);
    let _: Vec<_> = heard.try_iter().collect();
    let (passed, passes) = mpsc::channel();
    on_following(move |step| {
        if let crate::config::Following::Passed = step {
            let _ = passed.send(());
        }
    });
    let mut per_edit = Vec::new();
    let mut passes_per_edit = Vec::new();
    for size in [13.0, 14.0, 15.0] {
        save_by_rename(&settings.join("config.toml"), &font_size(size));
        settle(&core);
        passes_per_edit.push(passes.try_iter().count());
        let got: Vec<_> = heard.try_iter().collect();
        let broadcasts = got
            .iter()
            .filter(|(name, _)| name == "river-pilot-config")
            .count();
        let errors: Vec<_> = got
            .iter()
            .filter(|(name, _)| name == "river-pilot-error" || name == "river-pilot-notices")
            .map(|(_, payload)| payload.to_string())
            .collect();
        eprintln!("edit {size}: {broadcasts} broadcasts, errors {errors:?}");
        per_edit.push((broadcasts, errors.len()));
    }
    core.state.watcher.lock().take();
    fs_err::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
    eprintln!("per edit (broadcasts, errors): {per_edit:?}");
    assert!(
        per_edit.iter().all(|(_, errors)| *errors == 0),
        "each edit reported the refused watch again: {per_edit:?}"
    );
    assert!(
        passes_per_edit.iter().all(|passes| *passes == 0),
        "each edit ran a pass for the refused watch: {passes_per_edit:?}"
    );
}

/// The real watcher and its follower: the same race as
/// `the_config_watcher_applies_a_link_moved_back_during_a_pass_and_again_on_kqueue`,
/// driven through the follower's own hooks. Passes on Linux (inotify names the
/// link, and the handler reloads); fails on macOS (kqueue names only the folder).
#[test]
fn the_config_watcher_applies_a_link_moved_back_during_a_pass_and_again() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("home/.config/river-pilot");
    if config_subprocess(
        "the_config_watcher_applies_a_link_moved_back_during_a_pass_and_again",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let home = linked_memory_layout(&crate::config::directory());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, _heard) = watching_core(root.path());
    assert_eq!(linked_memory(&core), (true, true), "the start");
    let m = home.join("links/m");
    let stage = Arc::new(AtomicUsize::new(0));
    {
        let (m, stage) = (m.clone(), stage.clone());
        on_following(move |step| match step {
            crate::config::Following::Installed
                if stage
                    .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok() =>
            {
                repoint(&m, "l");
            }
            crate::config::Following::Passed
                if stage
                    .compare_exchange(1, 2, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok() =>
            {
                repoint(&m, "n");
            }
            _ => {}
        });
    }
    repoint(&m, "n");
    settle(&core);
    settle(&core);
    *crate::config::FOLLOWING.lock() = None;
    settle(&core);
    assert_eq!(stage.load(Ordering::SeqCst), 2, "the hooks ran");
    let (applied, file) = linked_memory(&core);
    core.state.watcher.lock().take();
    assert_eq!(
        applied, file,
        "memory.toml leads to off.toml, but the settings applied are on.toml's"
    );
}

/// The folder watch's claims
/// against what the kernel holds for its inotify instance, read from
/// `/proc/self/fdinfo/<inotify fd>`, and the paths claiming them against the
/// folders the config watcher records installed.
#[cfg(target_os = "linux")]
mod held_watches {
    use super::*;

    /// Settles, then: kernel watches == claimed watches, and claiming paths
    /// == installed folders.
    fn held_is_recorded(core: &crate::app::Core, what: &str) {
        settle(core);
        let (kernel, claimed, paths, installed) =
            core.state.watcher.lock().as_ref().unwrap().held();
        assert_eq!(kernel, claimed, "{what}: kernel watches vs claimed watches");
        assert_eq!(
            paths, installed,
            "{what}: claiming paths vs installed folders"
        );
        eprintln!("{what}: kernel {kernel:?} claimed {claimed:?} installed {installed:?}");
    }

    #[test]
    fn the_folder_watch_claims_are_what_inotify_holds() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let base = fs_err::canonicalize(dir.path()).unwrap();
        let (a, c, l) = (base.join("a"), base.join("c"), base.join("l"));
        fs_err::create_dir_all(&a).unwrap();
        fs_err::create_dir_all(&c).unwrap();
        for name in ["noise-a", "noise-b"] {
            fs_err::write(c.join(name), "").unwrap();
        }
        std::os::unix::fs::symlink(&a, &l).unwrap();
        let (sent, events) = mpsc::channel::<notify::Result<notify::Event>>();
        let gate = Arc::new(parking_lot::Mutex::new(()));
        let held_gate = gate.clone();
        let watch = crate::folder_watch::FolderWatch::start(move |event| {
            drop(held_gate.lock());
            let _ = sent.send(event);
        })
        .unwrap();
        let check = |what: &str| {
            watch.drain();
            let (kernel, claimed, paths) = watch.held();
            eprintln!("{what}: kernel {kernel:?} claimed {claimed:?} paths {paths:?}");
            assert_eq!(kernel, claimed, "{what}");
        };
        let drained = |what: &str| -> Vec<notify::Event> {
            watch.drain();
            let got: Vec<_> = events.try_iter().map(|event| event.unwrap()).collect();
            let shown: Vec<_> = got
                .iter()
                .filter(|event| {
                    !matches!(
                        event.kind,
                        notify::EventKind::Modify(notify::event::ModifyKind::Metadata(_))
                    )
                })
                .collect();
            eprintln!(
                "{what}: {} events, but attribute changes: {shown:?}",
                got.len()
            );
            got
        };
        for path in [&a, &l, &c] {
            watch.add(path).unwrap();
        }
        check("a, its link and c");
        assert_eq!(watch.held().1.len(), 2, "the link shares a's watch");
        // The link's claim given up: a keeps its watch.
        watch.remove(&l);
        check("the link removed");
        fs_err::write(a.join("f"), "x").unwrap();
        let got = drained("a change in a after the link went");
        assert!(
            got.iter().any(|event| event.paths == [a.join("f")]),
            "a still reports"
        );
        // Every path added again over its own claim (add's own release).
        for path in [&l, &a, &l, &c] {
            watch.add(path).unwrap();
        }
        check("added again over held claims");
        let got = drained("after re-adds");
        assert!(got.is_empty(), "stale IN_IGNORED reported: {got:?}");
        // Rescan's pass: every path removed, then every path added.
        for path in [&a, &c, &l] {
            watch.remove(path);
        }
        assert!(
            watch.held().0.is_empty(),
            "no kernel watch between the loops"
        );
        for path in [&a, &c, &l] {
            watch.add(path).unwrap();
        }
        check("removed and added again");
        // The queue overflowing while the handler is held.
        let capacity: usize = fs_err::read_to_string("/proc/sys/fs/inotify/max_queued_events")
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        {
            let _held = gate.lock();
            // The thread may take a whole read's worth before its handler
            // holds it: twice the queue's capacity overflows it.
            for change in 0..capacity * 2 {
                let name = if change % 2 == 0 {
                    "noise-a"
                } else {
                    "noise-b"
                };
                fs_err::set_permissions(c.join(name), std::fs::Permissions::from_mode(0o600))
                    .unwrap();
            }
            // a removed while the queue is full: its IN_IGNORED is lost.
            fs_err::remove_file(a.join("f")).unwrap();
            fs_err::remove_dir(&a).unwrap();
        }
        let got = drained("after the overflow");
        assert!(got.iter().any(|event| event.need_rescan()), "no Rescan");
        let (kernel, claimed, _) = watch.held();
        eprintln!("after overflow, before the pass: kernel {kernel:?} claimed {claimed:?}");
        // The pass after Rescan: every path removed, then each still there added.
        for path in [&a, &c, &l] {
            watch.remove(path);
        }
        fs_err::create_dir_all(&a).unwrap();
        for path in [&a, &c, &l] {
            watch.add(path).unwrap();
        }
        check("after the overflow's pass");
        // a removed with two claims: both go, with RemoveKind::Other each.
        fs_err::remove_dir(&a).unwrap();
        let got = drained("a removed");
        for path in [&a, &l] {
            assert!(
                got.iter().any(|event| event.kind
                    == notify::EventKind::Remove(notify::event::RemoveKind::Other)
                    && event.paths == [path.clone()]),
                "no Remove(Other) for {path:?}"
            );
        }
        check("a removed");
        assert_eq!(watch.held().2, [c.clone()].into_iter().collect());
        drop(watch);
    }

    /// The overflow test (`the_config_watcher_watches_everything_again_after_inotify_s_queue_overflows`),
    /// then the folder watch's claims against the kernel and the record.
    #[test]
    fn after_an_overflow_the_kernel_holds_what_is_recorded() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings");
        fs_err::create_dir_all(&settings).unwrap();
        if config_subprocess(
            "held_watches::after_an_overflow_the_kernel_holds_what_is_recorded",
            &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
        ) {
            return;
        }
        let settings = crate::config::directory();
        fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
        for name in ["noise-a", "noise-b"] {
            fs_err::write(settings.join(name), "noise").unwrap();
        }
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _entered = runtime.enter();
        let root = tempfile::tempdir().unwrap();
        let (core, heard) = watching_core(root.path());
        held_is_recorded(&core, "at the start");
        let (entered, entry) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        *crate::config::RELOAD_READ.lock() = Some(Box::new(move || {
            let _ = entered.send(());
            let _ = released.recv();
        }));
        {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(settings.join("config.toml"))
                .unwrap();
            file.write_all(font_size(13.0).as_bytes()).unwrap();
        }
        entry.recv_timeout(STEP).expect("held in its reload");
        let capacity: usize = fs_err::read_to_string("/proc/sys/fs/inotify/max_queued_events")
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        for change in 0..=capacity {
            let name = if change % 2 == 0 {
                "noise-a"
            } else {
                "noise-b"
            };
            fs_err::set_permissions(settings.join(name), std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
        fs_err::rename(&settings, settings.with_file_name("away")).unwrap();
        fs_err::create_dir_all(&settings).unwrap();
        fs_err::write(settings.join("config.toml"), font_size(14.0)).unwrap();
        release.send(()).unwrap();
        quiet(&core, &heard);
        held_is_recorded(&core, "after the overflow");
        save_by_rename(&settings.join("config.toml"), &font_size(19.0));
        broadcast_with_font_size(&core, &heard, 19.0, "a change after inotify dropped events");
        held_is_recorded(&core, "after a change");
        core.state.watcher.lock().take();
    }

    /// The alias test (`the_config_watcher_keeps_a_folder_s_watch_when_another_path_reached_it_for_a_moment`),
    /// then the folder watch's claims against the kernel and the record.
    #[test]
    fn after_an_alias_the_kernel_holds_what_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings");
        fs_err::create_dir_all(&settings).unwrap();
        if config_subprocess(
            "held_watches::after_an_alias_the_kernel_holds_what_is_recorded",
            &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
        ) {
            return;
        }
        let settings = crate::config::directory();
        let other = settings.with_file_name("other");
        let away = settings.with_file_name("away");
        fs_err::create_dir_all(&other).unwrap();
        fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
        fs_err::write(other.join("chat.toml"), "").unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _entered = runtime.enter();
        let root = tempfile::tempdir().unwrap();
        let (core, heard) = watching_core(root.path());
        held_is_recorded(&core, "at the start");
        let target = fs_err::canonicalize(&other).unwrap();
        let (link, put) = (settings.clone(), (other.clone(), away.clone()));
        let linked = std::sync::atomic::AtomicBool::new(false);
        let back = std::sync::atomic::AtomicBool::new(false);
        on_following(move |step| match step {
            crate::config::Following::BeforeAdd(folder)
                if *folder == target && !linked.swap(true, Ordering::SeqCst) =>
            {
                fs_err::rename(&put.0, &put.1).unwrap();
                std::os::unix::fs::symlink(&link, &put.0).unwrap();
            }
            crate::config::Following::Added(folder)
                if *folder == target
                    && linked.load(Ordering::SeqCst)
                    && !back.swap(true, Ordering::SeqCst) =>
            {
                fs_err::remove_file(&put.0).unwrap();
                fs_err::rename(&put.1, &put.0).unwrap();
            }
            _ => {}
        });
        std::os::unix::fs::symlink("../other/chat.toml", settings.join("chat.toml")).unwrap();
        quiet(&core, &heard);
        held_is_recorded(&core, "after the alias");
        save_by_rename(&settings.join("config.toml"), &font_size(19.0));
        broadcast_with_font_size(&core, &heard, 19.0, "a change in the folder watched first");
        held_is_recorded(&core, "after a change");
        // The other folder removed, and made again.
        fs_err::remove_file(settings.join("chat.toml")).unwrap();
        held_is_recorded(&core, "the link removed");
        fs_err::remove_dir_all(&other).unwrap();
        held_is_recorded(&core, "the other folder removed");
        core.state.watcher.lock().take();
    }

    /// The by-name test's moves (`the_config_watcher_watches_by_name_the_folders_without_settings_files`),
    /// with the kernel held to the record after each.
    #[test]
    fn through_repoints_and_replacements_the_kernel_holds_what_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("base/settings");
        if config_subprocess(
            "held_watches::through_repoints_and_replacements_the_kernel_holds_what_is_recorded",
            &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
        ) {
            return;
        }
        let settings = crate::config::directory();
        let base = settings.parent().unwrap().to_path_buf();
        for (folder, size) in [("one/river-pilot", 12.0), ("two/deep/river-pilot", 13.0)] {
            fs_err::create_dir_all(base.join(folder)).unwrap();
            fs_err::write(base.join(folder).join("config.toml"), font_size(size)).unwrap();
        }
        std::os::unix::fs::symlink("one/river-pilot", &settings).unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _entered = runtime.enter();
        let root = tempfile::tempdir().unwrap();
        let (core, heard) = watching_core(root.path());
        held_is_recorded(&core, "at the start");
        repoint(&settings, "two/deep/river-pilot");
        broadcast_with_font_size(&core, &heard, 13.0, "repointed");
        held_is_recorded(&core, "repointed");
        fs_err::rename(base.join("two/deep"), base.join("two/away")).unwrap();
        fs_err::create_dir_all(base.join("two/deep/river-pilot")).unwrap();
        fs_err::write(
            base.join("two/deep/river-pilot/config.toml"),
            font_size(14.0),
        )
        .unwrap();
        broadcast_with_font_size(&core, &heard, 14.0, "replaced");
        held_is_recorded(&core, "replaced");
        // Moved away and back.
        fs_err::rename(base.join("two"), base.join("three")).unwrap();
        held_is_recorded(&core, "moved away");
        fs_err::rename(base.join("three"), base.join("two")).unwrap();
        held_is_recorded(&core, "moved back");
        save_by_rename(
            &base.join("two/deep/river-pilot/config.toml"),
            &font_size(16.0),
        );
        broadcast_with_font_size(&core, &heard, 16.0, "a change after away and back");
        fs_err::remove_file(&settings).unwrap();
        fs_err::create_dir_all(&settings).unwrap();
        fs_err::write(settings.join("config.toml"), font_size(15.0)).unwrap();
        broadcast_with_font_size(&core, &heard, 15.0, "the link made a folder");
        held_is_recorded(&core, "the link made a folder");
        core.state.watcher.lock().take();
    }
}

/// Earlier rounds' reproductions on Linux, adapted to the current helpers (`broadcast_with_font_size`
/// takes the core; `quiet`/`settle` are the barriers in place of notify's
/// `configure`), each also holding the kernel's watches to the record.
#[cfg(target_os = "linux")]
mod held_watches_earlier {
    use super::*;

    fn held_is_recorded(core: &crate::app::Core, what: &str) {
        settle(core);
        let (kernel, claimed, paths, installed) =
            core.state.watcher.lock().as_ref().unwrap().held();
        assert_eq!(kernel, claimed, "{what}: kernel watches vs claimed watches");
        assert_eq!(
            paths, installed,
            "{what}: claiming paths vs installed folders"
        );
    }

    /// A second path to a folder watched, there for a moment, and given up: the folder keeps its watch.
    #[test]
    fn adding_a_temporary_alias_keeps_the_existing_watch() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings");
        if config_subprocess(
            "held_watches_earlier::adding_a_temporary_alias_keeps_the_existing_watch",
            &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
        ) {
            return;
        }
        let settings = crate::config::directory();
        let base = settings.parent().unwrap().to_path_buf();
        let target = base.join("target");
        let away = base.join("target-away");
        fs_err::create_dir_all(&settings).unwrap();
        fs_err::create_dir_all(&target).unwrap();
        fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
        fs_err::write(target.join("memory.toml"), "enabled = true\n").unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _entered = runtime.enter();
        let root = tempfile::tempdir().unwrap();
        let (core, heard) = watching_core(root.path());
        let watched_target = fs_err::canonicalize(&target).unwrap();
        let alias_to = settings.clone();
        let switched = std::sync::atomic::AtomicBool::new(false);
        let restored = std::sync::atomic::AtomicBool::new(false);
        on_following(move |step| match step {
            crate::config::Following::BeforeAdd(folder)
                if *folder == watched_target && !switched.swap(true, Ordering::SeqCst) =>
            {
                fs_err::rename(&watched_target, &away).unwrap();
                symlink(&alias_to, &watched_target).unwrap();
            }
            crate::config::Following::Added(folder)
                if *folder == watched_target && !restored.swap(true, Ordering::SeqCst) =>
            {
                fs_err::remove_file(&watched_target).unwrap();
                fs_err::rename(&away, &watched_target).unwrap();
            }
            _ => {}
        });
        symlink("../target/memory.toml", settings.join("memory.toml")).unwrap();
        quiet(&core, &heard);
        held_is_recorded(&core, "after the alias");
        save_by_rename(&settings.join("config.toml"), &font_size(19.0));
        broadcast_with_font_size(
            &core,
            &heard,
            19.0,
            "a later edit in the original watched folder",
        );
        held_is_recorded(&core, "after the edit");
        core.state.watcher.lock().take();
    }

    /// An unwatched folder above swapped before the open (`BeforeAdd`) and
    /// back once added.
    #[test]
    fn a_folder_swapped_above_during_an_add_is_not_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("top/g/base/settings");
        if config_subprocess(
            "held_watches_earlier::a_folder_swapped_above_during_an_add_is_not_recorded",
            &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
        ) {
            return;
        }
        let settings = crate::config::directory();
        let base = settings.parent().unwrap().to_path_buf();
        let top = base.parent().unwrap().parent().unwrap().to_path_buf();
        let other = top.with_file_name("other");
        let away = top.with_file_name("away");
        for tree in [&top, &other] {
            for (name, size) in [("first", 12.0), ("second", 13.0)] {
                fs_err::create_dir_all(tree.join("g/base").join(name)).unwrap();
                fs_err::write(
                    tree.join("g/base").join(name).join("config.toml"),
                    font_size(size),
                )
                .unwrap();
            }
            std::os::unix::fs::symlink("first", tree.join("g/base/settings")).unwrap();
        }
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _entered = runtime.enter();
        let root = tempfile::tempdir().unwrap();
        let (core, heard) = watching_core(root.path());
        let second = fs_err::canonicalize(base.join("second")).unwrap();
        let replaced = std::sync::atomic::AtomicBool::new(false);
        let restored = std::sync::atomic::AtomicBool::new(false);
        on_following(move |step| match step {
            crate::config::Following::BeforeAdd(folder)
                if folder == &second && !replaced.swap(true, Ordering::SeqCst) =>
            {
                fs_err::rename(&top, &away).unwrap();
                fs_err::rename(&other, &top).unwrap();
            }
            crate::config::Following::Added(folder)
                if folder == &second && !restored.swap(true, Ordering::SeqCst) =>
            {
                fs_err::rename(&top, &other).unwrap();
                fs_err::rename(&away, &top).unwrap();
            }
            _ => {}
        });
        repoint(&settings, "second");
        broadcast_with_font_size(
            &core,
            &heard,
            13.0,
            "the follower watches the original second",
        );
        quiet(&core, &heard);
        held_is_recorded(&core, "after the swap and back");
        save_by_rename(&settings.join("config.toml"), &font_size(19.0));
        broadcast_with_font_size(&core, &heard, 19.0, "the watch holds the folder recorded");
        core.state.watcher.lock().take();
    }

    /// A folder above renamed away and back: the folders below are watched again.
    #[test]
    fn restoring_a_folder_above_watches_the_folders_below_again() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("base/settings");
        if config_subprocess(
            "held_watches_earlier::restoring_a_folder_above_watches_the_folders_below_again",
            &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
        ) {
            return;
        }
        let settings = crate::config::directory();
        let base = settings.parent().unwrap().to_path_buf();
        let target = base.join("target");
        fs_err::create_dir_all(target.join("river-pilot")).unwrap();
        fs_err::write(target.join("river-pilot/config.toml"), font_size(12.0)).unwrap();
        std::os::unix::fs::symlink("target/river-pilot", &settings).unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _entered = runtime.enter();
        let root = tempfile::tempdir().unwrap();
        let (core, heard) = watching_core(root.path());
        let away = base.join("away");
        let restore = away.clone();
        let back = target.clone();
        let moved = std::sync::atomic::AtomicBool::new(false);
        let (restored, restoration) = mpsc::channel();
        on_following(move |step| {
            if let crate::config::Following::Asking = step
                && !moved.swap(true, Ordering::SeqCst)
            {
                fs_err::rename(&restore, &back).unwrap();
                restored.send(()).unwrap();
            }
        });
        fs_err::rename(&target, &away).unwrap();
        restoration.recv_timeout(STEP).unwrap();
        quiet(&core, &heard);
        held_is_recorded(&core, "after the ancestor away and back");
        save_by_rename(&settings.join("config.toml"), &font_size(19.0));
        broadcast_with_font_size(
            &core,
            &heard,
            19.0,
            "an edit after restoring a watched ancestor",
        );
        core.state.watcher.lock().take();
    }

    /// A folder replaced between its watch and the read of what it is: the watch is not counted for the folder now there.
    #[test]
    fn a_folder_replaced_between_its_watch_and_its_identity_is_not_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings");
        if config_subprocess(
            "held_watches_earlier::a_folder_replaced_between_its_watch_and_its_identity_is_not_recorded",
            &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
        ) {
            return;
        }
        let settings = crate::config::directory();
        let base = settings.parent().unwrap().to_path_buf();
        for (name, size) in [("first", 12.0), ("second", 13.0)] {
            fs_err::create_dir_all(base.join(name)).unwrap();
            fs_err::write(base.join(name).join("config.toml"), font_size(size)).unwrap();
        }
        std::os::unix::fs::symlink("first", &settings).unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _entered = runtime.enter();
        let root = tempfile::tempdir().unwrap();
        let (core, heard) = watching_core(root.path());
        let second = fs_err::canonicalize(base.join("second")).unwrap();
        let away = second.with_file_name("away");
        let moved = std::sync::atomic::AtomicBool::new(false);
        on_following(move |step| {
            if let crate::config::Following::Added(path) = step
                && path == &second
                && !moved.swap(true, Ordering::SeqCst)
            {
                fs_err::rename(&second, &away).unwrap();
                fs_err::create_dir_all(&second).unwrap();
                fs_err::write(second.join("config.toml"), font_size(14.0)).unwrap();
            }
        });
        repoint(&settings, "second");
        broadcast_with_font_size(&core, &heard, 14.0, "the replacement folder");
        quiet(&core, &heard);
        held_is_recorded(&core, "after the replacement");
        save_by_rename(&settings.join("config.toml"), &font_size(19.0));
        broadcast_with_font_size(
            &core,
            &heard,
            19.0,
            "a later edit in the folder counted as watched",
        );
        core.state.watcher.lock().take();
    }

    /// The same folder moved away and back: it is watched again.
    #[test]
    fn restoring_the_same_folder_keeps_it_watched() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings");
        fs_err::create_dir_all(&settings).unwrap();
        if config_subprocess(
            "held_watches_earlier::restoring_the_same_folder_keeps_it_watched",
            &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
        ) {
            return;
        }
        let settings = crate::config::directory();
        let base = settings.parent().unwrap().to_path_buf();
        fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _entered = runtime.enter();
        let root = tempfile::tempdir().unwrap();
        let (core, heard) = watching_core(root.path());
        let target = settings.clone();
        let away = base.join("away");
        let restore = away.clone();
        let moved = std::sync::atomic::AtomicBool::new(false);
        let (restored, restoration) = mpsc::channel();
        on_following(move |step| {
            if let crate::config::Following::Asking = step
                && !moved.swap(true, Ordering::SeqCst)
            {
                fs_err::rename(&restore, &target).unwrap();
                restored.send(()).unwrap();
            }
        });
        fs_err::rename(&settings, &away).unwrap();
        restoration.recv_timeout(STEP).unwrap();
        quiet(&core, &heard);
        held_is_recorded(&core, "after away and back");
        save_by_rename(&settings.join("config.toml"), &font_size(19.0));
        broadcast_with_font_size(
            &core,
            &heard,
            19.0,
            "an edit after the identical folder was restored",
        );
        core.state.watcher.lock().take();
    }
}

// ---- The config watcher: what this round's fixes pin ----

/// A settings file whose link leads through a link into itself
/// (`links/a -> a/x`): the watcher starts and runs on, in a process of its
/// own, which a resolve that never ended would have aborted; the settings,
/// which the system cannot load while the loop is there, apply once it is
/// gone, the link that made it followed as any other.
#[test]
fn the_config_watcher_runs_on_through_a_settings_link_into_itself() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("home/.config/river-pilot");
    if config_subprocess(
        "the_config_watcher_runs_on_through_a_settings_link_into_itself",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let home = settings.parent().unwrap().parent().unwrap().to_path_buf();
    fs_err::create_dir_all(&settings).unwrap();
    fs_err::create_dir_all(home.join("links")).unwrap();
    fs_err::create_dir_all(home.join("values")).unwrap();
    fs_err::write(home.join("values/memory.toml"), "enabled = true\n").unwrap();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    std::os::unix::fs::symlink("a/x", home.join("links/a")).unwrap();
    std::os::unix::fs::symlink("../../links/a/memory.toml", settings.join("memory.toml")).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (sent, heard) = mpsc::channel();
    let core =
        crate::session_tests::core_with(root.path(), Arc::new(SettingsBroadcasts(sent))).unwrap();
    crate::config::watch(&core).unwrap();
    settle(&core);
    // An edit the watcher sees, handled while the loop is there.
    save_by_rename(&settings.join("config.toml"), &font_size(13.0));
    settle(&core);
    while heard.try_recv().is_ok() {}
    // The loop gone: the link leads to the folder of values.
    repoint(&home.join("links/a"), "../values");
    broadcast_with_font_size(&core, &heard, 13.0, "the settings once the loop is gone");
    assert!(core.state.config.lock().memory.enabled);
    core.state.watcher.lock().take();
}

/// On macOS, a folder notify refuses every time (as one it cannot take): it
/// is asked for once, and not again while it is as it was, so its asking is
/// no change that makes a watch, whose report asks for a pass, which asks for
/// it again. A second asking with nothing changed would stop the refusing,
/// ending what would otherwise not end, and be counted. Changed, it is asked
/// for again, by the next change seen.
#[cfg(target_os = "macos")]
#[test]
fn the_config_watcher_asks_once_for_a_folder_notify_refuses_while_it_is_as_it_was() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_asks_once_for_a_folder_notify_refuses_while_it_is_as_it_was",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let values = settings.with_file_name("values");
    fs_err::create_dir_all(&values).unwrap();
    let refused = fs_err::canonicalize(&values).unwrap();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    fs_err::write(values.join("chat.toml"), "").unwrap();
    std::os::unix::fs::symlink("../values/chat.toml", settings.join("chat.toml")).unwrap();
    let asked = Arc::new(std::sync::atomic::AtomicU64::new(0));
    {
        let (asked, refused) = (asked.clone(), refused.clone());
        *crate::config::REFUSE_CONTENTS_ROOT.lock() = Some(Arc::new(move |folder| {
            *folder == refused && asked.fetch_add(1, Ordering::SeqCst) == 0
        }));
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let installed = || core.state.watcher.lock().as_ref().unwrap().installed();
    for size in [13.0, 14.0] {
        save_by_rename(&settings.join("config.toml"), &font_size(size));
        broadcast_with_font_size(&core, &heard, size, "an edit beside the folder refused");
    }
    let times = asked.load(Ordering::SeqCst);
    assert_eq!(times, 1, "the folder refused was asked for {times} times");
    assert!(!installed().contains_key(&refused));
    // The folder changed (its mode): the next change seen asks for it again.
    *crate::config::REFUSE_CONTENTS_ROOT.lock() = None;
    fs_err::set_permissions(&values, std::fs::Permissions::from_mode(0o700)).unwrap();
    save_by_rename(&settings.join("config.toml"), &font_size(15.0));
    broadcast_with_font_size(&core, &heard, 15.0, "an edit once the folder changed");
    assert!(
        installed().contains_key(&refused),
        "the folder was not asked for again once it changed"
    );
    core.state.watcher.lock().take();
}

/// A pass that panics ends the follower: it says it ends, and a test that
/// waits for it to be idle is not left waiting.
#[test]
fn a_config_watcher_pass_that_panics_ends_the_follower_and_nothing_waits_on_it() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "a_config_watcher_pass_that_panics_ends_the_follower_and_nothing_waits_on_it",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, _heard) = watching_core(root.path());
    let (exited, exits) = mpsc::channel();
    let armed = std::sync::atomic::AtomicBool::new(true);
    on_following(move |step| match step {
        crate::config::Following::Resolved if armed.swap(false, Ordering::SeqCst) => {
            panic!("a pass a test failed");
        }
        crate::config::Following::Exiting => {
            let _ = exited.send(());
        }
        _ => {}
    });
    let dropped =
        notify::Event::new(notify::EventKind::Other).set_flag(notify::event::Flag::Rescan);
    core.state
        .watcher
        .lock()
        .as_ref()
        .unwrap()
        .deliver(&core, &dropped);
    exits
        .recv_timeout(STEP)
        .expect("the follower did not end after its pass panicked");
    // Hand edits now go unnoticed: a card says so and how to fix it, with
    // no error text.
    let raised = cards(&core, "Settings changes not followed");
    assert_eq!(raised.len(), 1, "{raised:?}");
    assert!(
        raised[0].text.contains("Restart River Pilot"),
        "{}",
        raised[0].text
    );
    assert!(
        !raised[0].text.contains("a pass a test failed"),
        "{}",
        raised[0].text
    );
    let idle = core.state.watcher.lock().as_ref().unwrap().when_idle();
    idle();
    core.state.watcher.lock().take();
}

/// The "Settings changes not followed" card lives in the daemon's memory:
/// a restart, which follows the settings again, starts without it.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_starts_without_the_settings_changes_not_followed_card() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let model = "http://127.0.0.1:9";
    let core = crate::stop_all_tests::core_with_model(root.path(), model)?;
    crate::errors::needs_you(
        &core,
        "Settings changes not followed",
        "Restart River Pilot.",
    );
    assert_eq!(cards(&core, "Settings changes not followed").len(), 1);
    let restarted = crate::stop_all_tests::reopen_with(core, || {
        crate::stop_all_tests::core_with_model(root.path(), model)
    })
    .await?;
    assert!(cards(&restarted, "Settings changes not followed").is_empty());
    Ok(())
}

/// On macOS, the probe's folder deleted while the watcher runs is made again
/// by the next watch made, which then reports; and only the last watch's
/// file is left in it, whichever watches made none (`HOLD_PROBE_START`).
#[cfg(target_os = "macos")]
#[test]
fn the_config_watcher_makes_its_probe_folder_again_and_leaves_one_file_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_makes_its_probe_folder_again_and_leaves_one_file_in_it",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    for folder in ["values", "more"] {
        fs_err::create_dir_all(base.join(folder)).unwrap();
    }
    fs_err::write(base.join("values/chat.toml"), "").unwrap();
    fs_err::write(base.join("more/memory.toml"), "").unwrap();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let probe = || core.state.watcher.lock().as_ref().unwrap().probe_files();
    let installed = || core.state.watcher.lock().as_ref().unwrap().installed();
    // A watch that makes no file, then one that does.
    crate::config::HOLD_PROBE_START.store(true, Ordering::SeqCst);
    std::os::unix::fs::symlink("../values/chat.toml", settings.join("chat.toml")).unwrap();
    quiet(&core, &heard);
    crate::config::HOLD_PROBE_START.store(false, Ordering::SeqCst);
    std::os::unix::fs::symlink("../more/memory.toml", settings.join("memory.toml")).unwrap();
    quiet(&core, &heard);
    let (folder, files) = probe().expect("no probe");
    assert_eq!(
        files.len(),
        1,
        "files left in the probe's folder: {files:?}"
    );
    // The folder deleted: the next watch made makes it again, and reports.
    // No barrier through FSEvents while the probe's folder is gone (it is
    // the barrier's): one step, the pass the change asks for, which makes
    // the next watch; then the barrier, through the folder made again.
    let (passed, passes) = mpsc::channel();
    on_following(move |step| {
        if let crate::config::Following::Passed = step {
            let _ = passed.send(());
        }
    });
    fs_err::remove_dir_all(&folder).unwrap();
    fs_err::remove_file(settings.join("memory.toml")).unwrap();
    passes
        .recv_timeout(STEP)
        .expect("no pass for the link removed");
    quiet(&core, &heard);
    let values = fs_err::canonicalize(base.join("values")).unwrap();
    assert!(folder.is_dir(), "the probe's folder was not made again");
    assert!(
        installed().contains_key(&values),
        "the watch made after the probe's folder went did not report"
    );
    let (_, files) = probe().expect("no probe");
    assert_eq!(
        files.len(),
        1,
        "files left in the probe's folder: {files:?}"
    );
    core.state.watcher.lock().take();
}

/// On macOS, a probe that cannot be made leaves the watcher running: a
/// change to the settings applies; and the next watch made makes the probe,
/// and is known to report.
#[cfg(target_os = "macos")]
#[test]
fn the_config_watcher_runs_on_without_a_probe_and_makes_it_with_the_next_watch() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_runs_on_without_a_probe_and_makes_it_with_the_next_watch",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let values = settings.with_file_name("values");
    fs_err::create_dir_all(&values).unwrap();
    fs_err::write(values.join("chat.toml"), "").unwrap();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    crate::config::FAIL_NEXT_PROBE.store(true, Ordering::SeqCst);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (sent, heard) = mpsc::channel();
    let core =
        crate::session_tests::core_with(root.path(), Arc::new(SettingsBroadcasts(sent))).unwrap();
    crate::config::watch(&core).expect("the watcher did not start without a probe");
    // No barrier through FSEvents without a probe: one step, the edit.
    save_by_rename(&settings.join("config.toml"), &font_size(13.0));
    loop {
        let payload = heard
            .recv_timeout(STEP)
            .expect("an edit made without a probe did not apply");
        if payload["editor"]["fontSize"].as_f64() == Some(13.0) {
            break;
        }
    }
    // The next watch made makes the probe.
    std::os::unix::fs::symlink("../values/chat.toml", settings.join("chat.toml")).unwrap();
    loop {
        let made = core.state.watcher.lock().as_ref().unwrap().probe_files();
        if made.is_some() {
            break;
        }
        passes_one(&heard);
    }
    settle(&core);
    let values = fs_err::canonicalize(&values).unwrap();
    assert!(
        core.state
            .watcher
            .lock()
            .as_ref()
            .unwrap()
            .installed()
            .contains_key(&values),
        "the watch made with the probe did not report"
    );
    core.state.watcher.lock().take();
}

/// Waits, within a step, for the next settings broadcast.
#[cfg(target_os = "macos")]
fn passes_one(heard: &mpsc::Receiver<serde_json::Value>) {
    heard
        .recv_timeout(STEP)
        .expect("no settings broadcast within a step");
}

/// On macOS, while the watches made since are not known to report, the
/// folders of the last one known to report count as watched (it is kept),
/// and theirs do not: a watch not known to report is never the one kept.
#[cfg(target_os = "macos")]
#[test]
fn the_config_watcher_counts_only_the_folders_of_a_watch_known_to_report() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "the_config_watcher_counts_only_the_folders_of_a_watch_known_to_report",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    let base = settings.parent().unwrap().to_path_buf();
    for folder in ["values", "more"] {
        fs_err::create_dir_all(base.join(folder)).unwrap();
    }
    fs_err::write(base.join("values/chat.toml"), "").unwrap();
    fs_err::write(base.join("more/memory.toml"), "").unwrap();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let installed = || core.state.watcher.lock().as_ref().unwrap().installed();
    let folder = fs_err::canonicalize(&settings).unwrap();
    let values = fs_err::canonicalize(base.join("values")).unwrap();
    let more = fs_err::canonicalize(base.join("more")).unwrap();
    crate::config::HOLD_PROBE_START.store(true, Ordering::SeqCst);
    std::os::unix::fs::symlink("../values/chat.toml", settings.join("chat.toml")).unwrap();
    quiet(&core, &heard);
    let now = installed();
    assert!(
        now.contains_key(&folder),
        "the kept watch's folder is not counted"
    );
    assert!(
        !now.contains_key(&values),
        "a watch not known to report counted"
    );
    save_by_rename(&settings.join("config.toml"), &font_size(13.0));
    broadcast_with_font_size(&core, &heard, 13.0, "an edit in the kept watch's folder");
    std::os::unix::fs::symlink("../more/memory.toml", settings.join("memory.toml")).unwrap();
    quiet(&core, &heard);
    let now = installed();
    crate::config::HOLD_PROBE_START.store(false, Ordering::SeqCst);
    core.state.watcher.lock().take();
    assert!(
        now.contains_key(&folder),
        "the kept watch's folder is not counted"
    );
    assert!(
        !now.contains_key(&values) && !now.contains_key(&more),
        "a watch not known to report was kept: {now:?}"
    );
}

/// On Linux without `/proc` (`folder_watch::NO_PROC`), each folder is watched
/// by its path: through a repointed settings folder link and a folder
/// replaced under its name, the kernel holds what is recorded, and edits
/// apply.
#[cfg(target_os = "linux")]
#[test]
fn the_config_watcher_without_proc_holds_what_it_records() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("home/.config/river-pilot");
    if config_subprocess(
        "the_config_watcher_without_proc_holds_what_it_records",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    crate::folder_watch::NO_PROC.store(true, Ordering::SeqCst);
    let settings = crate::config::directory();
    let home = settings.parent().unwrap().parent().unwrap().to_path_buf();
    fs_err::create_dir_all(home.join(".config")).unwrap();
    for (tree, size) in [("one", 12.0), ("two", 14.0)] {
        fs_err::create_dir_all(home.join(tree).join("river-pilot")).unwrap();
        fs_err::write(
            home.join(tree).join("river-pilot/config.toml"),
            font_size(size),
        )
        .unwrap();
    }
    std::os::unix::fs::symlink("../one/river-pilot", &settings).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    let held = |what: &str| {
        let (kernel, claimed, _, installed) = core.state.watcher.lock().as_ref().unwrap().held();
        assert_eq!(
            kernel, claimed,
            "{what}: the kernel holds what is not claimed"
        );
        assert!(!installed.is_empty(), "{what}: nothing recorded");
    };
    held("at the start");
    repoint(&settings, "../two/river-pilot");
    broadcast_with_font_size(&core, &heard, 14.0, "the repointed link's settings");
    held("after the repointing");
    fs_err::rename(home.join("two/river-pilot"), home.join("two/away")).unwrap();
    fs_err::create_dir_all(home.join("two/river-pilot")).unwrap();
    fs_err::write(home.join("two/river-pilot/config.toml"), font_size(15.0)).unwrap();
    broadcast_with_font_size(&core, &heard, 15.0, "the folder replaced under its name");
    held("after the replacement");
    save_by_rename(&home.join("two/river-pilot/config.toml"), &font_size(16.0));
    broadcast_with_font_size(&core, &heard, 16.0, "an edit in the folder now there");
    core.state.watcher.lock().take();
}

/// On Linux, a barrier of the folder watch (`drain`) asked for while its
/// thread, woken by another barrier, has read neither its wake nor which
/// barriers are asked for: the wake it reads is both's, so the barriers it
/// then reads as asked for include the second, and both are answered,
/// with nothing else to wake it.
#[cfg(target_os = "linux")]
#[test]
fn a_folder_watch_barrier_asked_as_its_thread_wakes_is_answered() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings");
    fs_err::create_dir_all(&settings).unwrap();
    if config_subprocess(
        "a_folder_watch_barrier_asked_as_its_thread_wakes_is_answered",
        &[("RIVER_PILOT_CONFIG_DIR", settings.as_os_str())],
    ) {
        return;
    }
    let settings = crate::config::directory();
    fs_err::write(settings.join("config.toml"), font_size(12.0)).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _entered = runtime.enter();
    let root = tempfile::tempdir().unwrap();
    let (core, heard) = watching_core(root.path());
    quiet(&core, &heard);
    let (reached, reach) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let released = parking_lot::Mutex::new(released);
    let armed = std::sync::atomic::AtomicBool::new(true);
    on_following(move |step| {
        if let crate::config::Following::Polled = step
            && std::thread::current().name() == Some("river-pilot-config-folders")
            && armed.swap(false, Ordering::SeqCst)
        {
            let _ = reached.send(());
            let _ = released.lock().recv();
        }
    });
    let (first, second) = {
        let slot = core.state.watcher.lock();
        let watcher = slot.as_ref().unwrap();
        (watcher.folder_drainer(), watcher.folder_drainer())
    };
    let first = std::thread::spawn(first);
    reach
        .recv_timeout(STEP)
        .expect("the folder watch's thread did not wake for the first barrier");
    let asked = core
        .state
        .watcher
        .lock()
        .as_ref()
        .unwrap()
        .when_drain_asked();
    let second = std::thread::spawn(second);
    asked();
    release.send(()).unwrap();
    first.join().unwrap();
    second.join().unwrap();
    core.state.watcher.lock().take();
}

/// On Linux, a path re-added while another path to the same folder claims
/// its inotify watch (the kernel gives both the one watch): the other's
/// claim keeps the watch, so the kernel holds what is claimed.
#[cfg(target_os = "linux")]
#[test]
fn re_adding_a_path_keeps_the_watch_another_path_shares() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs_err::create_dir_all(&folder).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink("folder", &link).unwrap();
    let watch = crate::folder_watch::FolderWatch::start(|_| {}).unwrap();
    watch.add(&folder).unwrap();
    watch.add(&link).unwrap();
    let (kernel, claimed, _) = watch.held();
    assert_eq!(
        claimed.len(),
        1,
        "the link does not share the folder's watch"
    );
    assert_eq!(kernel, claimed);
    watch.add(&link).unwrap();
    let (kernel_after, claimed_after, paths) = watch.held();
    assert_eq!(
        kernel_after, claimed_after,
        "the kernel holds other watches than are claimed, by {paths:?}"
    );
    assert_eq!(kernel_after, kernel, "the folder's watch was given up");
}

/// Two applies of settings that name a workspace, made at once in a fresh
/// store (as the macOS config watcher's first reload can meet a change the
/// app makes, onboarding's choice of a workspace among them), make one
/// "Welcome to River Pilot" thread: every apply holds `PUBLISH`, the welcome's
/// pending row is read, its thread made and the row marked done under one
/// hold of the store, and the thread's id is the row's own. A later apply
/// makes none.
#[tokio::test(flavor = "multi_thread")]
async fn applies_made_at_once_in_a_fresh_store_make_one_welcome_thread() {
    let (_root, core) = crate::session_tests::core().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    fs_err::create_dir_all(&workspace).unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(
        &path,
        format!("defaultWorkspace = {:?}\n", workspace.display()),
    )
    .unwrap();
    let config = crate::config::load(&path).unwrap();
    let welcomes = || {
        core.state
            .store
            .lock()
            .threads()
            .unwrap()
            .into_iter()
            .filter(|thread| thread.title == "Welcome to River Pilot")
            .map(|thread| thread.id)
            .collect::<Vec<_>>()
    };
    assert!(welcomes().is_empty(), "precondition: no welcome yet");
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let applies: Vec<_> = (0..2)
        .map(|_| {
            let core = core.clone();
            let config = config.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                crate::config::apply_for_test(&core, config)
            })
        })
        .collect();
    for apply in applies {
        apply.join().unwrap().unwrap();
    }
    let made = welcomes();
    assert_eq!(made.len(), 1, "two applies at once made {made:?}");
    let row = core.state.store.lock().welcome().unwrap();
    assert_eq!(
        row["threadId"],
        json!(made[0]),
        "the welcome made is not the row's"
    );
    crate::config::apply_for_test(&core, config).unwrap();
    assert_eq!(welcomes(), made, "a later apply made another welcome");
}

/// The startup-problems card's words, as shown.
fn startup_card(core: &crate::app::Core) -> String {
    core.state
        .notices
        .lock()
        .iter()
        .filter(|notice| notice.title == crate::errors::STARTUP_PROBLEMS)
        .map(|notice| notice.text.clone())
        .collect()
}

/// River Pilot's settings did not load, so it runs closed (`degrade`): the card
/// names the settings file that does not read, and no save writes over it,
/// which stays byte for byte; another settings file still saves.
#[tokio::test(flavor = "multi_thread")]
async fn a_settings_file_that_does_not_read_is_never_written_over_while_river_pilot_runs_closed() {
    let (_root, core) = crate::session_tests::core().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let status_bar = dir.path().join("status-bar.toml");
    fs_err::write(&config, "").unwrap();
    fs_err::write(&status_bar, "items = [not toml").unwrap();
    let bad = fs_err::read(&status_bar).unwrap();
    let error = crate::config::load(&config).unwrap_err();
    crate::config::degrade(&core, &config, &error);
    let named = format!("{} is damaged.", status_bar.display());
    let card = startup_card(&core);
    assert!(card.contains(&named), "{card}");
    assert!(
        card.contains("keeps every thread paused and links to no other computer or model provider"),
        "{card}"
    );
    let refused = crate::config::replace_file(&status_bar, "items = []\n").unwrap_err();
    assert!(format!("{refused:#}").contains(&named), "{refused:#}");
    assert_eq!(
        fs_err::read(&status_bar).unwrap(),
        bad,
        "a save wrote over the bad file"
    );
    // Scoped to that file: another settings file still saves.
    let hosts = dir.path().join("hosts.toml");
    crate::config::Hosts::default().save_to(&hosts).unwrap();
    assert!(hosts.exists());
}

/// A working folder that is gone fails the load, as it always has
/// (`load_from` checks the folder), so River Pilot runs closed and the card names
/// the folder as missing. Nothing is held, so Settings saves a folder that
/// is there; that save takes effect at the restart the card asks for.
#[tokio::test(flavor = "multi_thread")]
async fn a_working_folder_that_is_gone_is_named_missing_and_can_be_changed() {
    let (_root, core) = crate::session_tests::core().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let gone = dir.path().join("gone");
    fs_err::write(
        &config,
        format!("defaultWorkspace = {:?}\n", gone.display().to_string()),
    )
    .unwrap();
    let error = crate::config::load(&config).unwrap_err();
    let before = core.state.config.lock().default_workspace.clone();
    crate::config::degrade(&core, &config, &error);
    let card = startup_card(&core);
    assert!(
        card.contains(&format!("{} is missing.", gone.display())),
        "{card}"
    );
    let there = dir.path().join("work");
    fs_err::create_dir(&there).unwrap();
    crate::config::patch_at(&core, &config, json!({"defaultWorkspace": there})).unwrap();
    assert!(
        crate::config::load(&config).is_ok(),
        "the saved folder reads at the restart"
    );
    assert_eq!(
        core.state.config.lock().default_workspace,
        before,
        "nothing applies before the restart"
    );
}

/// While River Pilot runs closed the window shows the closed settings, so a save
/// of one of them (a provider list is saved whole) is refused and leaves the
/// file as it was; a save of any other setting goes through.
#[tokio::test(flavor = "multi_thread")]
async fn a_save_of_a_setting_shown_closed_is_refused_while_river_pilot_runs_closed() {
    let (_root, core) = crate::session_tests::core().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let gone = dir.path().join("gone");
    fs_err::write(
        &config,
        format!("defaultWorkspace = {:?}\n", gone.display().to_string()),
    )
    .unwrap();
    let error = crate::config::load(&config).unwrap_err();
    crate::config::degrade(&core, &config, &error);
    let saved = fs_err::read(&config).unwrap();
    for patch in [
        json!({"providers": []}),
        json!({"signIns": {}}),
        json!({"policy": {"shell": "auto"}}),
        json!({"sharedDaemon": {"enabled": false}}),
        json!({"updates": {"automatic": true}}),
        json!({"phones": {"enabled": true}}),
        json!({"keepAwake": true}),
    ] {
        let refused = crate::config::patch_at(&core, &config, patch.clone()).unwrap_err();
        assert!(
            format!("{refused:#}").contains("could not read its settings"),
            "{patch}: {refused:#}"
        );
        assert_eq!(
            fs_err::read(&config).unwrap(),
            saved,
            "{patch} wrote the file"
        );
    }
    // Another setting saves: here the one that fixes the settings.
    let there = dir.path().join("work");
    fs_err::create_dir(&there).unwrap();
    crate::config::patch_at(&core, &config, json!({"defaultWorkspace": there})).unwrap();
    assert!(crate::config::load(&config).is_ok());
}

/// The phones' connections, as closed settings show them, are unset (off):
/// while River Pilot runs closed a save of them is refused as any setting shown
/// closed is, and `connections.toml` stays byte for byte.
#[tokio::test(flavor = "multi_thread")]
async fn a_save_of_the_phones_connections_is_refused_while_river_pilot_runs_closed() {
    let (_root, core) = crate::session_tests::core().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let gone = dir.path().join("gone");
    fs_err::write(
        &config,
        format!("defaultWorkspace = {:?}\n", gone.display().to_string()),
    )
    .unwrap();
    let connections = crate::config::connections_path(&config);
    fs_err::write(
        &connections,
        "phones = true\nrelays = \"none\"\nlookup = \"none\"\nlisten = [\"127.0.0.1\"]\nport = 0\n",
    )
    .unwrap();
    let error = crate::config::load(&config).unwrap_err();
    crate::config::degrade(&core, &config, &error);
    let saved = fs_err::read(&connections).unwrap();
    for patch in [
        json!({"connections": {"phones": false}}),
        json!({"connections": {"relays": "default"}}),
        json!({"connections": {"listen": "all"}}),
    ] {
        let refused = crate::config::patch_at(&core, &config, patch.clone()).unwrap_err();
        assert_eq!(
            format!("{refused:#}"),
            "River Pilot could not read its settings, so this one stays as you saved it. Fix the file River Pilot names and restart River Pilot to change it.",
            "{patch}"
        );
        assert_eq!(
            fs_err::read(&connections).unwrap(),
            saved,
            "{patch} wrote connections.toml"
        );
    }
}

/// A rejected `phones` or `connections` patch must validate and fail on its
/// primary file before mirroring the switch to the companion file, leaving
/// both files byte-identical on error.
#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_phones_or_connections_patch_leaves_its_companion_file_untouched() {
    let (_root, core) = crate::session_tests::core().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let phones = crate::config::Phones::path(&config);
    let connections = crate::config::connections_path(&config);
    fs_err::write(
        &phones,
        "enabled = true\naddress = \"127.0.0.1\"\nport = 8722\n",
    )
    .unwrap();
    fs_err::write(
        &connections,
        "phones = true\nrelays = \"none\"\nlisten = [\"127.0.0.1\"]\nport = 7842\n",
    )
    .unwrap();
    let phones_before = fs_err::read(&phones).unwrap();
    let connections_before = fs_err::read(&connections).unwrap();

    // 1. Invalid `phones` patch carrying `enabled: false` must not mutate connections.toml.
    let err = crate::config::patch_at(
        &core,
        &config,
        json!({"phones": {"enabled": false, "port": "not-a-port"}}),
    )
    .unwrap_err();
    assert!(!err.to_string().is_empty());
    assert_eq!(
        fs_err::read(&connections).unwrap(),
        connections_before,
        "rejected phones patch mutated connections.toml"
    );
    assert_eq!(fs_err::read(&phones).unwrap(), phones_before);

    // 2. Invalid `connections` patch carrying `phones: false` must not mutate phones.toml.
    let err = crate::config::patch_at(
        &core,
        &config,
        json!({"connections": {"phones": false, "relays": ["http://not-https.example/"]}}),
    )
    .unwrap_err();
    assert!(!err.to_string().is_empty());
    assert_eq!(
        fs_err::read(&phones).unwrap(),
        phones_before,
        "rejected connections patch mutated phones.toml"
    );
    assert_eq!(fs_err::read(&connections).unwrap(), connections_before);
}

#[test]
fn config_close_clears_connections_and_phones_migration_fields() {
    let open = crate::config::Config {
        phones: crate::config::Phones {
            enabled: true,
            ..Default::default()
        },
        connections: Some(river_pilot_net::settings::Connections {
            phones: Some(true),
            ..Default::default()
        }),
        phones_moving: Some("example.invalid".into()),
        phones_moved: true,
        ..Default::default()
    };
    let closed = open.close();
    assert!(!closed.phones.enabled);
    assert!(closed.connections.is_none());
    assert!(closed.phones_moving.is_none());
    assert!(!closed.phones_moved);
}

/// A setting that is wrong in a file that reads is named as such, and the
/// file is not held: a save may fix it.
#[tokio::test(flavor = "multi_thread")]
async fn a_bad_setting_in_a_file_that_reads_is_named_and_not_held() {
    let (_root, core) = crate::session_tests::core().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    fs_err::write(&config, "notASetting = 1\n").unwrap();
    let error = crate::config::load(&config).unwrap_err();
    crate::config::degrade(&core, &config, &error);
    let card = startup_card(&core);
    assert!(
        card.contains(&format!(
            "{} has a setting River Pilot cannot use.",
            config.display()
        )),
        "{card}"
    );
    crate::config::replace_file(&config, "defaultEffort = \"high\"\n").unwrap();
}

/// The path a failed load names: the longest settings file the error
/// names, else the path it quotes, else config.toml.
#[test]
fn a_failed_load_names_the_file_it_failed_on() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    fs_err::write(&config, "").unwrap();
    let name = dir.path().join("status-bar");
    let file = dir.path().join("status-bar.toml");
    fs_err::write(&name, "").unwrap();
    fs_err::write(&file, "").unwrap();
    let said = |text: String| anyhow::anyhow!(text);
    assert_eq!(
        crate::config::unloaded(&config, &said(format!("reading {}", file.display()))),
        file
    );
    let elsewhere = std::path::PathBuf::from("/nowhere/work");
    assert_eq!(
        crate::config::unloaded(
            &config,
            &said("Opening working folder /nowhere/work: failed to canonicalize path `/nowhere/work`: No such file".into())
        ),
        elsewhere
    );
    assert_eq!(
        crate::config::unloaded(&config, &said("no path".into())),
        config
    );
}

/// Each setting `Config::closed` holds is at least as strict as any a user
/// may have chosen, so River Pilot running on it never does what they turned off.
#[test]
fn closed_settings_ask_before_every_edit_and_command() {
    let closed = crate::config::Config::closed();
    assert_eq!(closed.policy.edits, river_pilot_harness::Auto::Ask);
    assert_eq!(closed.policy.shell, river_pilot_harness::Auto::Ask);
}

#[test]
fn closed_settings_call_no_provider_and_hold_no_sign_in() {
    // Settings a user may have had: every preset's providers and a sign-in.
    let open = crate::config::Config {
        providers: crate::provider::presets()
            .iter()
            .flat_map(|preset| preset.providers.iter().cloned())
            .collect(),
        sign_ins: [("work".into(), crate::oauth::SignInConfig::default())].into(),
        ..crate::config::Config::default()
    };
    assert!(!open.providers.is_empty());
    let closed = open.close();
    assert!(closed.providers.is_empty(), "{:?}", closed.providers);
    assert!(closed.sign_ins.is_empty());
    assert!(crate::config::Config::closed().providers.is_empty());
}

#[test]
fn closed_settings_link_no_host_and_open_no_link() {
    // Shared mode: no host dialed (`peers::dial_all`), no trusted host link
    // taken, no `open_url` or `open_path` sent to a window.
    assert!(crate::config::Config::closed().shared_daemon.enabled);
}

#[test]
fn closed_settings_install_no_update_and_listen_for_no_phone() {
    let closed = crate::config::Config::closed();
    assert!(!closed.updates.automatic);
    assert!(!closed.phones.enabled);
    assert!(!closed.keep_awake);
}

/// The Needs-you cards titled `title` the daemon shows now.
fn cards(core: &crate::app::Core, title: &str) -> Vec<crate::errors::Notice> {
    core.state
        .notices
        .lock()
        .iter()
        .filter(|notice| notice.title == title)
        .cloned()
        .collect()
}

/// A `config.toml` that does not load raises one Needs-you card saying what
/// to do, never the parser's words; a second failed save is the same card,
/// not another; and the next reload that loads withdraws it.
#[tokio::test(flavor = "multi_thread")]
async fn a_config_that_does_not_load_raises_one_card_until_one_that_does() {
    let (_root, core) = crate::session_tests::core().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(&path, "fontSize = [not toml").unwrap();
    crate::config::reload_at(&core, &path);
    let raised = cards(&core, "Settings not applied");
    assert_eq!(raised.len(), 1, "{raised:?}");
    assert_eq!(
        raised[0].text,
        "River Pilot could not use its settings files (config.toml or one beside it) and keeps the settings it had. Fix the file you last changed and save it again; the details are in the daemon log."
    );
    fs_err::write(&path, "fontSize = [still not toml").unwrap();
    crate::config::reload_at(&core, &path);
    let again = cards(&core, "Settings not applied");
    assert_eq!(
        again.len(),
        1,
        "a second failed save stacked a card: {again:?}"
    );
    assert_eq!(again[0].id, raised[0].id);
    fs_err::write(&path, "").unwrap();
    crate::config::reload_at(&core, &path);
    assert!(cards(&core, "Settings not applied").is_empty());
}

#[test]
fn host_access_defaults_to_off_until_explicitly_allowed() {
    use crate::config::{Access, HostAccess};

    assert_eq!(Access::default(), Access::Off);
    assert_eq!(HostAccess::default().of("unknown-host"), Access::Off);

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let loaded = load(&path).unwrap();
    assert_eq!(loaded.host_access.of("peer-1"), Access::Off);

    let allowed = patch_file(&path, json!({"hostAccess": {"hosts": {"peer-1": "allow"}}})).unwrap();
    assert_eq!(allowed.host_access.of("peer-1"), Access::Allow);
    assert_eq!(allowed.host_access.of("peer-2"), Access::Off);
}

#[test]
fn patching_world_readable_config_toml_tightens_permissions_to_0600() {
    use std::os::unix::fs::PermissionsExt;

    // Regular manually created 0644 config.toml is tightened to 0600 on update.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs_err::write(&path, "defaultEffort = \"low\"\n").unwrap();
    fs_err::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        fs_err::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o644
    );

    patch_file(&path, json!({"keepAwake": false})).unwrap();
    assert_eq!(
        fs_err::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // Symlinked 0644 config.toml is also tightened to 0600 while preserving the symlink.
    let link_dir = tempfile::tempdir().unwrap();
    let real = link_dir.path().join("dotfiles/my-river-pilot.toml");
    fs_err::create_dir_all(real.parent().unwrap()).unwrap();
    fs_err::write(&real, "defaultEffort = \"low\"\n").unwrap();
    fs_err::set_permissions(&real, std::fs::Permissions::from_mode(0o644)).unwrap();
    let link = link_dir.path().join("config.toml");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    patch_file(&link, json!({"keepAwake": false})).unwrap();
    assert!(
        fs_err::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs_err::metadata(&real).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

/// A newer daemon ignores leftover `telemetry.toml` files (valid, opted-in, or
/// malformed) and legacy `telemetry` patches from older windows without error,
/// and omits `telemetry` from `for_clients()` so older windows offer no opt-ins.
#[test]
fn legacy_telemetry_toml_and_patches_are_ignored_without_error() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    let telemetry_path = dir.path().join("telemetry.toml");
    fs_err::write(&config_path, "").unwrap();

    // 1. Valid opted-in telemetry.toml with usage fields.
    fs_err::write(
        &telemetry_path,
        "metrics = true\ntraces = true\nusage = true\nusageToken = \"0123456789abcdef0123456789abcdef\"\nusageVersion = 9\nusageInstall = \"install-1\"\n",
    )
    .unwrap();
    let loaded = crate::config::load(&config_path).unwrap();
    let client = loaded.for_clients().unwrap();
    assert!(
        client.get("telemetry").is_none(),
        "for_clients() must omit telemetry: {client}"
    );

    // 2. Malformed telemetry.toml does not break loading config.toml.
    fs_err::write(&telemetry_path, "not valid toml [[[").unwrap();
    crate::config::load(&config_path).unwrap();

    // 3. Legacy `telemetry` patch from an older window succeeds as a no-op
    //    and leaves config.toml without any telemetry section.
    crate::config::patch_file(
        &config_path,
        serde_json::json!({
            "telemetry": {
                "metrics": true,
                "traces": true,
                "usage": true,
                "usageToken": "00000000000000000000000000000000"
            }
        }),
    )
    .unwrap();
    let saved = fs_err::read_to_string(&config_path).unwrap();
    assert!(!saved.contains("telemetry"), "{saved}");
}

/// `connections.phones` stays tri-state (`None` unset, `Some(false)` explicit
/// off, `Some(true)` on) across `config::load`, `config::patch_file`, and
/// `for_clients()`, while `phones::status` normalizes unset to boolean `false`
/// for desktop UI backwards compatibility.
#[tokio::test(flavor = "multi_thread")]
async fn connections_phones_tri_state_is_preserved_across_load_and_patch() {
    let (_root, core) = crate::session_tests::core().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    let connections_path = crate::config::connections_path(&config_path);
    fs_err::write(&config_path, "").unwrap();

    // 1. Missing connections.toml -> connections is None (unset).
    let fresh = crate::config::load(&config_path).unwrap();
    assert!(fresh.connections.is_none());
    assert!(fresh.for_clients().unwrap()["connections"].is_null());
    // phones::status exposes effective defaults (`phones: false`) on a fresh
    // install so older CLIs' `phones disable` still persists explicit false,
    // while keeping `connections` null while a legacy phones.toml move pends.
    {
        let mut cfg = core.state.config.lock();
        cfg.connections = None;
        cfg.phones_moving = None;
    }
    assert_eq!(
        crate::phones::status(&core).unwrap()["connections"]["phones"],
        json!(false)
    );
    core.state.config.lock().phones_moving = Some("old.invalid".into());
    assert!(crate::phones::status(&core).unwrap()["connections"].is_null());
    core.state.config.lock().phones_moving = None;

    // 2. connections.toml without a `phones` key -> phones stays None across load & patch.
    fs_err::write(
        &connections_path,
        "relays = \"none\"\nlisten = [\"127.0.0.1\"]\nport = 0\n",
    )
    .unwrap();
    let unset = crate::config::load(&config_path).unwrap();
    assert_eq!(unset.connections.as_ref().unwrap().phones, None);
    assert!(
        unset.for_clients().unwrap()["connections"]
            .get("phones")
            .is_none(),
        "for_clients() must keep unset phones absent so peers can distinguish it from explicit false"
    );
    let patched_unset =
        crate::config::patch_file(&config_path, json!({"connections": {"port": 41234}})).unwrap();
    assert_eq!(patched_unset.connections.as_ref().unwrap().phones, None);
    assert_eq!(patched_unset.connections.as_ref().unwrap().port, 41234);
    let unset_disk = fs_err::read_to_string(&connections_path).unwrap();
    assert!(
        !unset_disk.contains("phones"),
        "patching another connections key must not turn unset into phones = false: {unset_disk}"
    );
    // phones::status normalizes unset to boolean `false` for PhoneSettings.tsx / phones --json.
    core.state.config.lock().connections = patched_unset.connections.clone();
    let status = crate::phones::status(&core).unwrap();
    assert_eq!(status["connections"]["phones"], json!(false));

    // 3. Explicit `phones = false` stays Some(false) across load & patch.
    let explicit_off =
        crate::config::patch_file(&config_path, json!({"connections": {"phones": false}})).unwrap();
    assert_eq!(
        explicit_off.connections.as_ref().unwrap().phones,
        Some(false)
    );
    assert_eq!(
        explicit_off.for_clients().unwrap()["connections"]["phones"],
        json!(false)
    );
    let patched_off =
        crate::config::patch_file(&config_path, json!({"connections": {"port": 41235}})).unwrap();
    assert_eq!(
        patched_off.connections.as_ref().unwrap().phones,
        Some(false)
    );
    let off_disk = fs_err::read_to_string(&connections_path).unwrap();
    assert!(
        off_disk.contains("phones = false"),
        "explicit phones = false must stay persisted: {off_disk}"
    );

    // 4. Explicit `phones = true` stays Some(true).
    let enabled =
        crate::config::patch_file(&config_path, json!({"connections": {"phones": true}})).unwrap();
    assert_eq!(enabled.connections.as_ref().unwrap().phones, Some(true));
    assert_eq!(
        enabled.for_clients().unwrap()["connections"]["phones"],
        json!(true)
    );
    assert!(
        fs_err::read_to_string(&connections_path)
            .unwrap()
            .contains("phones = true")
    );
}
