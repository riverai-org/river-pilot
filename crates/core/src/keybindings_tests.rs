use std::collections::BTreeMap;

use crate::keybindings::{ACTIONS, Keybindings, accelerator, chord, load, rollback_keys};

fn with_file(text: &str) -> (tempfile::TempDir, std::path::PathBuf, Keybindings) {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    fs_err::write(dir.path().join("keybindings.toml"), text).unwrap();
    let keybindings = load(&config, &BTreeMap::new());
    let path = dir.path().join("keybindings.toml");
    (dir, path, keybindings)
}

#[test]
fn no_file_keeps_every_default() {
    let dir = tempfile::tempdir().unwrap();
    let keybindings = load(&dir.path().join("config.toml"), &BTreeMap::new());
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings, Keybindings::default().bindings);
    assert_eq!(keybindings.bindings["new_thread"], ["cmd+n"]);
    assert_eq!(keybindings.bindings["stop"], ["cmd+\\"]);
    assert_eq!(keybindings.bindings.len(), ACTIONS.len());
}

#[test]
fn defaults_are_canonical_and_conflict_free() {
    let dir = tempfile::tempdir().unwrap();
    let defaults = Keybindings::default().bindings;
    let rebound: String = defaults
        .iter()
        .map(|(action, keys)| format!("{action} = {}\n", toml::Value::from(keys.clone())))
        .collect();
    fs_err::write(dir.path().join("keybindings.toml"), rebound).unwrap();
    let keybindings = load(&dir.path().join("config.toml"), &BTreeMap::new());
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings, defaults);
    for keys in defaults.values() {
        for key in keys {
            assert_eq!(&chord(key).unwrap(), key);
        }
    }
}

#[test]
fn overrides_replace_defaults_and_accept_strings_lists_and_unbinding() {
    let (_dir, _path, keybindings) = with_file(
        "# mine\nsend = \"Cmd+Enter\"\nnewline = [\"enter\", \"shift+enter\"]\nnew_thread = \"\"\nselect_thread = \"alt+{n}\"\n",
    );
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["send"], ["cmd+enter"]);
    assert_eq!(keybindings.bindings["newline"], ["enter", "shift+enter"]);
    assert!(keybindings.bindings["new_thread"].is_empty());
    assert_eq!(keybindings.bindings["select_thread"], ["alt+{n}"]);
    assert_eq!(keybindings.bindings["stop"], ["cmd+\\"]);
}

#[test]
fn bad_entries_name_the_file_and_line_and_keep_their_defaults() {
    let (_dir, path, keybindings) = with_file(
        "stop = \"mod+k\"\n\nsned = \"enter\"\nopen_plans = \"mod+hyper+p\"\nopen_prs = \"mod+enterr\"\nfocus_composer = 3\nnew_thread = \"mod+{n}\"\n",
    );
    let path = path.display();
    assert_eq!(
        keybindings.errors,
        [
            format!(
                "{path}:3: unknown action \"sned\"; the actions are listed in River Pilot's docs/keyboard-shortcuts.md"
            ),
            format!(
                "{path}:4: open_plans = \"mod+hyper+p\": unknown modifier \"hyper\"; use cmd, ctrl, shift, or alt"
            ),
            format!("{path}:5: open_prs = \"mod+enterr\": unknown key \"enterr\""),
            format!("{path}:6: focus_composer must be a chord string or a list of chord strings"),
            format!(
                "{path}:7: new_thread = \"mod+{{n}}\": only select_thread and go_to_tab take {{n}}"
            ),
        ]
    );
    let defaults = Keybindings::default().bindings;
    for action in ["new_thread", "focus_composer", "open_plans", "open_prs"] {
        assert_eq!(keybindings.bindings[action], defaults[action], "{action}");
    }
    assert_eq!(keybindings.bindings["stop"], ["cmd+k"]);
}

#[test]
fn a_chord_on_two_actions_is_an_error_and_both_keep_their_defaults() {
    let (_dir, path, keybindings) =
        with_file("open_plans = \"mod+k\"\nopen_prs = \"cmd+K\"\nstop = \"mod+n\"\n");
    let path = path.display();
    assert_eq!(
        keybindings.errors,
        [
            format!(
                "{path}:1: open_plans and open_prs (at {path}:2) both use \"cmd+k\"; both keep their defaults"
            ),
            format!(
                "{path}:3: stop uses \"cmd+n\", the default for new_thread; stop keeps its default. Set new_thread = \"\" to free the chord"
            ),
        ]
    );
    assert!(keybindings.bindings["open_plans"].is_empty());
    assert!(keybindings.bindings["open_prs"].is_empty());
    assert_eq!(keybindings.bindings["stop"], ["cmd+\\"]);
}

#[test]
fn a_freed_chord_can_move_and_scoped_actions_share_chords_across_scopes() {
    let (_dir, _path, keybindings) = with_file(
        "new_thread = \"\"\nstop = \"mod+n\"\nbuild_plan = \"enter\"\nselect_thread = \"mod+shift+{n}\"\n",
    );
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["stop"], ["cmd+n"]);
    assert_eq!(keybindings.bindings["build_plan"], ["enter"]);

    // An explicit numbered override still clashes with a single-digit override on the same chord.
    let (_dir, path, keybindings) =
        with_file("select_thread = \"mod+shift+{n}\"\nopen_daily = \"mod+shift+3\"\n");
    assert_eq!(
        keybindings.errors,
        [format!(
            "{}:2: open_daily and select_thread (at {}:1) both use \"cmd+shift+3\"; both keep their defaults",
            path.display(),
            path.display()
        )]
    );
    assert!(keybindings.bindings["select_thread"].is_empty());
    assert!(keybindings.bindings["open_daily"].is_empty());
}

/// Clients treat a shifted key's two spellings as one chord, but bindings
/// made under either spelling stay as written, on one action or on two,
/// since a build that matched a chord literally accepted them.
#[test]
fn both_spellings_of_a_shifted_key_stay_as_written() {
    let (_dir, _path, keybindings) = with_file(
        "send = [\"shift+/\", \"shift+?\"]\nopen_daily = \"mod+shift+}\"\nopen_plans = \"mod+shift+]\"\n",
    );
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["send"], ["shift+/", "shift+?"]);
    assert_eq!(keybindings.bindings["open_daily"], ["cmd+shift+}"]);
    assert_eq!(keybindings.bindings["open_plans"], ["cmd+shift+]"]);
    assert_eq!(keybindings.legacy_keys()["open_plans"], "mod+shift+]");
    // The favorite-model default keeps its spelling, so an override made
    // while the other spelling was free survives an upgrade.
    assert_eq!(
        keybindings.bindings["cycle_favorite_model"],
        ["cmd+shift+?"]
    );
    let (_dir, _path, keybindings) = with_file("send = \"mod+shift+/\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["send"], ["cmd+shift+/"]);
    assert_eq!(
        keybindings.bindings["cycle_favorite_model"],
        ["cmd+shift+?"]
    );
    let (_dir, path, keybindings) = with_file("open_daily = \"mod+shift+?\"\n");
    assert_eq!(
        keybindings.errors,
        [format!(
            "{}:1: open_daily uses \"cmd+shift+?\", the default for cycle_favorite_model; open_daily keeps its default. Set cycle_favorite_model = \"\" to free the chord",
            path.display()
        )]
    );
}

#[test]
fn a_syntax_error_names_its_line_and_keeps_every_default() {
    let (_dir, path, keybindings) = with_file("send = \"enter\"\nnewline = \"shift+enter\n");
    assert_eq!(keybindings.errors.len(), 1);
    assert!(
        keybindings.errors[0].starts_with(&format!("{}:2: ", path.display())),
        "{:?}",
        keybindings.errors
    );
    assert_eq!(keybindings.bindings, Keybindings::default().bindings);
}

#[test]
fn legacy_config_keys_apply_beneath_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    fs_err::write(
        dir.path().join("keybindings.toml"),
        "new_thread = \"mod+t\"\n",
    )
    .unwrap();
    let legacy = BTreeMap::from([
        ("new_thread".to_owned(), "mod+g".to_owned()),
        ("open_plans".to_owned(), "mod+ ".to_owned()),
        ("open_prs".to_owned(), "mod+b".to_owned()),
    ]);
    let keybindings = load(&config, &legacy);
    assert_eq!(keybindings.bindings["new_thread"], ["cmd+t"]);
    assert_eq!(keybindings.bindings["open_plans"], ["cmd+space"]);
    assert_eq!(keybindings.legacy_keys()["open_plans"], "mod+ ");
    let legacy = load(
        &config,
        &BTreeMap::from([("stop".to_owned(), "mod+backspace".to_owned())]),
    );
    assert_eq!(legacy.legacy_keys()["stop"], "mod+backspace");
    assert_eq!(
        keybindings.errors,
        [format!(
            "{} [keys] open_prs: open_prs uses \"cmd+b\", the default for toggle_sidebar; open_prs keeps its default. Set toggle_sidebar = \"\" to free the chord",
            config.display()
        )]
    );
}

#[test]
fn chords_canonicalize_and_map_to_menu_accelerators() {
    assert_eq!(chord("Shift+Cmd+K").unwrap(), "cmd+shift+k");
    assert_eq!(chord("mod+k").unwrap(), "cmd+k");
    assert_eq!(chord("command+k").unwrap(), "cmd+k");
    assert_eq!(chord("ctrl+alt+Up").unwrap(), "ctrl+alt+arrowup");
    assert_eq!(chord("Alt+Control+Cmd+K").unwrap(), "cmd+ctrl+alt+k");
    assert_eq!(chord("mod++").unwrap(), "cmd++");
    assert!(chord("mod+shift").is_err());
    assert!(chord("mod+cmd+k").is_err());
    assert!(chord("ctrl+control+k").is_err());
    assert_eq!(
        accelerator("cmd+shift+.").as_deref(),
        Some("CmdOrCtrl+Shift+.")
    );
    assert_eq!(accelerator("cmd+alt+w").as_deref(), Some("CmdOrCtrl+Alt+W"));
    assert_eq!(accelerator("ctrl+w").as_deref(), Some("Control+W"));
    assert_eq!(
        accelerator("cmd+ctrl+shift+w").as_deref(),
        Some("CmdOrCtrl+Control+Shift+W")
    );
    assert_eq!(accelerator("enter").as_deref(), Some("Enter"));
    assert_eq!(accelerator("cmd+{n}"), None);
    assert_eq!(accelerator("cmd++"), None);
    assert_eq!(accelerator("cmd+é"), None);
    assert_eq!(accelerator("cmd+\\").as_deref(), Some("CmdOrCtrl+\\"));
    assert_eq!(accelerator("cmd+f5").as_deref(), Some("CmdOrCtrl+F5"));
    // A client of a host from before `ctrl` meant Control passes chords
    // spelled with `mod`.
    assert_eq!(
        accelerator("mod+shift+s").as_deref(),
        Some("CmdOrCtrl+Shift+S")
    );
    assert_eq!(accelerator("hyper+s"), None);
}

/// `mod` and `cmd` are Command and `ctrl` is Control, so a file written
/// before `ctrl` meant Control keeps its Command chords, and Command and
/// Control chords on one key are different chords.
#[test]
fn command_and_control_are_separate_modifiers() {
    let (_dir, _path, keybindings) = with_file(
        "open_plans = \"mod+k\"\nopen_prs = \"ctrl+k\"\nopen_daily = \"Control+Shift+K\"\nsend = [\"cmd+enter\", \"ctrl+enter\"]\n",
    );
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["open_plans"], ["cmd+k"]);
    assert_eq!(keybindings.bindings["open_prs"], ["ctrl+k"]);
    assert_eq!(keybindings.bindings["open_daily"], ["ctrl+shift+k"]);
    assert_eq!(keybindings.bindings["send"], ["cmd+enter", "ctrl+enter"]);
    // A Control chord can take a Command default's key without freeing it.
    let (_dir, _path, keybindings) = with_file("stop = \"ctrl+n\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["new_thread"], ["cmd+n"]);

    let (_dir, path, keybindings) = with_file("open_plans = \"mod+k\"\nopen_prs = \"cmd+k\"\n");
    assert_eq!(
        keybindings.errors,
        [format!(
            "{path}:1: open_plans and open_prs (at {path}:2) both use \"cmd+k\"; both keep their defaults",
            path = path.display()
        )]
    );
}

/// Builds from before `ctrl` meant Control read `bindings`, where their
/// native menu takes only `mod`, `shift`, and `alt`, and run the first action
/// a chord reaches. Newer clients read `chords`.
#[test]
fn older_clients_get_the_table_spelled_with_mod_and_no_chord_twice() {
    let (_dir, _path, keybindings) = with_file(
        "open_plans = \"ctrl+e\"\nsave = \"ctrl+s\"\nopen_prs = [\"ctrl+j\", \"cmd+shift+r\"]\nrefresh_all = \"\"\nsend = \"ctrl+enter\"\nselect_thread = [\"cmd+{n}\", \"ctrl+{n}\"]\n",
    );
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    let wire = serde_json::to_value(&keybindings).unwrap();
    assert_eq!(wire["chords"]["open_plans"], serde_json::json!(["ctrl+e"]));
    assert_eq!(
        wire["chords"]["quote_selection"],
        serde_json::json!(["cmd+e"])
    );
    assert_eq!(wire["errors"], serde_json::json!([]));
    let legacy: BTreeMap<String, Vec<String>> =
        serde_json::from_value(wire["bindings"].clone()).unwrap();
    assert_eq!(legacy, keybindings.legacy_bindings());
    assert_eq!(legacy.len(), ACTIONS.len());
    for (action, keys) in &legacy {
        for chord in keys {
            let modifiers = match chord.strip_suffix("++") {
                Some(modifiers) => modifiers,
                None => chord
                    .rsplit_once('+')
                    .map_or("", |(modifiers, _)| modifiers),
            };
            assert!(
                modifiers
                    .split('+')
                    .all(|part| ["", "mod", "shift", "alt"].contains(&part)),
                "{action} = {chord}"
            );
        }
    }
    // ⌃E would reach ⌘E's action there, so it is left out; a Control
    // chord whose Command form is free keeps working there, as either.
    assert!(legacy["open_plans"].is_empty());
    assert_eq!(legacy["quote_selection"], ["mod+e"]);
    assert_eq!(legacy["save"], ["mod+s"]);
    assert_eq!(legacy["open_prs"], ["mod+shift+r", "mod+j"]);
    assert_eq!(keybindings.legacy_keys()["open_prs"], "mod+shift+r");
    // Scopes that never see the same key event keep both.
    assert_eq!(legacy["send"], ["mod+enter"]);
    assert_eq!(legacy["build_plan"], ["mod+enter"]);
    assert_eq!(legacy["select_thread"], ["mod+{n}"]);

    // Those builds take ⌘⇧/ for either spelling of the key and prefer the
    // one spelled as reported, so a Control chord on the other spelling
    // would take ⌘⇧/ from the favorite-model default.
    let (_dir, _path, keybindings) = with_file(
        "open_plans = \"ctrl+shift+/\"\nopen_prs = \"cmd+shift+!\"\nselect_thread = [\"cmd+{n}\", \"ctrl+shift+{n}\"]\nopen_daily = \"ctrl+shift+a\"\n",
    );
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    let legacy = keybindings.legacy_bindings();
    assert_eq!(legacy["cycle_favorite_model"], ["mod+shift+?"]);
    assert!(legacy["open_plans"].is_empty());
    // ⇧1 types `!`, which a Command chord already holds, so the shifted
    // Control family is left out too.
    assert_eq!(legacy["open_prs"], ["mod+shift+!"]);
    assert_eq!(legacy["select_thread"], ["mod+{n}"]);
    // A Control chord whose every spelling is free keeps working there.
    assert_eq!(legacy["open_daily"], ["mod+shift+a"]);
    // Command chords keep their distinct spellings on different actions.
    let (_dir, _path, keybindings) =
        with_file("cycle_favorite_model = \"cmd+shift+?\"\nopen_daily = \"cmd+shift+/\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.legacy_bindings()["open_daily"], ["mod+shift+/"]);
    assert_eq!(
        keybindings.legacy_bindings()["cycle_favorite_model"],
        ["mod+shift+?"]
    );
}

#[test]
fn a_menu_shortcut_takes_one_chord_the_menu_can_show() {
    let (_dir, path, keybindings) = with_file(
        "settings = [\"mod+,\", \"mod+k\"]\nstop_all = \"mod+shift++\"\nsave = \"mod+alt+s\"\nrefresh_all = \"mod+é\"\n",
    );
    let path = path.display();
    assert_eq!(
        keybindings.errors,
        [
            format!("{path}:1: settings is a native menu shortcut and takes one chord"),
            format!("{path}:2: stop_all = \"mod+shift++\": the native menu cannot show this chord"),
            format!("{path}:4: refresh_all = \"mod+é\": the native menu cannot show this chord"),
        ]
    );
    assert_eq!(keybindings.bindings["save"], ["cmd+alt+s"]);
}

#[test]
fn rollback_keys_project_the_first_effective_chord_for_builds_before_the_file() {
    let rollback = rollback_keys(&serde_json::json!({
        "new_thread": [],
        "stop": ["", "mod+k"],
        "focus_composer": null,
        "open_plans": "mod+space",
        "open_prs": "Control+P",
        "open_instructions": "mod+i",
        "send": "mod+enter",
    }));
    assert_eq!(
        serde_json::Value::Object(rollback),
        serde_json::json!({
            "new_thread": "",
            "stop": "cmd+k",
            "focus_composer": null,
            "open_plans": "cmd+ ",
            "open_prs": "ctrl+p",
        })
    );
    let dir = tempfile::tempdir().unwrap();
    fs_err::write(
        dir.path().join("keybindings.toml"),
        "open_instructions = \"mod+i\"\n",
    )
    .unwrap();
    let keybindings = load(&dir.path().join("config.toml"), &BTreeMap::new());
    assert_eq!(keybindings.legacy_keys()["open_instructions"], "mod+i");
}

#[test]
fn the_debug_thread_default_gives_way_to_a_chord_already_bound() {
    let (_dir, _path, keybindings) = with_file("");
    assert_eq!(keybindings.bindings["new_debug_thread"], ["cmd+shift+d"]);

    let (_dir, _path, keybindings) = with_file("open_daily = \"mod+shift+d\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["open_daily"], ["cmd+shift+d"]);
    assert!(keybindings.bindings["new_debug_thread"].is_empty());
}

/// ⌘⇧C arrived after people could bind it themselves, so their binding wins.
#[test]
fn the_chief_of_staff_default_gives_way_to_a_chord_already_bound() {
    let (_dir, _path, keybindings) = with_file("");
    assert_eq!(keybindings.bindings["open_chief"], ["cmd+shift+c"]);

    let (_dir, _path, keybindings) = with_file("open_daily = \"cmd+shift+c\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["open_daily"], ["cmd+shift+c"]);
    assert!(keybindings.bindings["open_chief"].is_empty());
}

/// ⌘K arrived after people could bind it themselves, so their binding wins.
#[test]
fn the_command_palette_default_gives_way_to_a_chord_already_bound() {
    let (_dir, _path, keybindings) = with_file("");
    assert_eq!(keybindings.bindings["command_palette"], ["cmd+k"]);

    let (_dir, _path, keybindings) = with_file("stop = \"cmd+K\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["stop"], ["cmd+k"]);
    assert!(keybindings.bindings["command_palette"].is_empty());

    let (_dir, _path, keybindings) = with_file("command_palette = \"mod+shift+p\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["command_palette"], ["cmd+shift+p"]);
}

/// ⌘1–9 moved from `select_thread` to `go_to_tab` with `yields: true`, so existing
/// user overrides on `select_thread` or individual digits keep working without errors.
#[test]
fn go_to_tab_defaults_to_cmd_n_and_yields_to_existing_overrides() {
    let defaults = Keybindings::default().bindings;
    assert_eq!(defaults["go_to_tab"], ["cmd+{n}"]);
    assert!(defaults["open_briefs"].is_empty());
    assert!(defaults["select_thread"].is_empty());

    // Users who already swapped go_to_tab and select_thread keep working cleanly.
    let (_dir, _path, keybindings) =
        with_file("go_to_tab = \"mod+{n}\"\nselect_thread = \"\"\nopen_briefs = \"ctrl+b\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["go_to_tab"], ["cmd+{n}"]);
    assert!(keybindings.bindings["select_thread"].is_empty());
    assert_eq!(keybindings.bindings["open_briefs"], ["ctrl+b"]);

    // An existing explicit select_thread = "mod+{n}" override keeps winning while go_to_tab yields.
    let (_dir, _path, keybindings) = with_file("select_thread = \"mod+{n}\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["select_thread"], ["cmd+{n}"]);
    assert!(keybindings.bindings["go_to_tab"].is_empty());

    // A single-digit override like open_daily = "mod+3" also makes go_to_tab yield cleanly.
    let (_dir, _path, keybindings) = with_file("open_daily = \"mod+3\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["open_daily"], ["cmd+3"]);
    assert!(keybindings.bindings["go_to_tab"].is_empty());

    // go_to_tab is chords-only so legacy_bindings() stays empty and preserves older clients' ctrl+1 overrides.
    // Wire `chords` also defers untouched `go_to_tab` when an explicit `ctrl` override collides on
    // Linux/Windows (`cmd` == `ctrl`), so older chords-capable clients without `go_to_tab.yields`
    // fall back to their unbound default instead of stealing `ctrl+1` / `ctrl+3`.
    let (_dir, _path, keybindings) = with_file("select_thread = \"\"\nopen_daily = \"ctrl+3\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["go_to_tab"], ["cmd+{n}"]);
    assert_eq!(keybindings.bindings["open_daily"], ["ctrl+3"]);
    assert!(keybindings.bindings["select_thread"].is_empty());
    let wire = serde_json::to_value(&keybindings).unwrap();
    assert!(
        wire["chords"].get("go_to_tab").is_none(),
        "untouched go_to_tab must be omitted from wire chords when a ctrl+digit override exists: {wire}"
    );
    assert_eq!(wire["chords"]["open_daily"], serde_json::json!(["ctrl+3"]));
    assert_eq!(wire["chords"]["select_thread"], serde_json::json!([]));
    let legacy = keybindings.legacy_bindings();
    assert!(legacy["go_to_tab"].is_empty());
    assert_eq!(legacy["open_daily"], ["mod+3"]);

    // Numbered ctrl+{n} overrides on select_thread also defer untouched go_to_tab in wire chords.
    let (_dir, _path, keybindings) = with_file("select_thread = \"ctrl+{n}\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    let wire = serde_json::to_value(&keybindings).unwrap();
    assert!(wire["chords"].get("go_to_tab").is_none());
    assert_eq!(
        wire["chords"]["select_thread"],
        serde_json::json!(["ctrl+{n}"])
    );

    // Without a conflicting ctrl+digit override, wire chords publishes go_to_tab = ["cmd+{n}"].
    let (_dir, _path, keybindings) = with_file("open_daily = \"ctrl+d\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    let wire = serde_json::to_value(&keybindings).unwrap();
    assert_eq!(wire["chords"]["go_to_tab"], serde_json::json!(["cmd+{n}"]));

    // An explicit go_to_tab = "cmd+{n}" override is never omitted from wire chords.
    let (_dir, _path, keybindings) =
        with_file("go_to_tab = \"cmd+{n}\"\nopen_daily = \"ctrl+3\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    let wire = serde_json::to_value(&keybindings).unwrap();
    assert_eq!(wire["chords"]["go_to_tab"], serde_json::json!(["cmd+{n}"]));

    // A same-modifier cmd+3 override yields go_to_tab to explicit [] in wire chords.
    let (_dir, _path, keybindings) = with_file("open_daily = \"cmd+3\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    let wire = serde_json::to_value(&keybindings).unwrap();
    assert_eq!(wire["chords"]["go_to_tab"], serde_json::json!([]));

    // Invalid non-{n} override on go_to_tab keeps its default (cmd+{n}) and reports the error.
    let (_dir, path, rejected) = with_file("go_to_tab = \"mod+1\"\n");
    assert_eq!(
        rejected.errors,
        [format!(
            "{}:1: go_to_tab = \"mod+1\": the chord must end in {{n}}, such as \"cmd+{{n}}\"",
            path.display()
        )]
    );
    assert_eq!(rejected.bindings["go_to_tab"], ["cmd+{n}"]);
}

/// ⇧⌘A arrived after people could bind it themselves, so their binding wins.
#[test]
fn search_tabs_default_yields_and_close_other_tabs_rebinds() {
    let (_dir, _path, keybindings) = with_file("");
    assert_eq!(keybindings.bindings["search_tabs"], ["cmd+shift+a"]);
    assert!(keybindings.bindings["close_other_tabs"].is_empty());

    let (_dir, _path, keybindings) =
        with_file("open_daily = \"cmd+shift+a\"\nclose_other_tabs = \"cmd+alt+shift+w\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["open_daily"], ["cmd+shift+a"]);
    assert!(keybindings.bindings["search_tabs"].is_empty());
    assert_eq!(
        keybindings.bindings["close_other_tabs"],
        ["cmd+shift+alt+w"]
    );

    // An existing ctrl+shift+a override keeps its legacy mod+shift+a binding for
    // older clients that do not know search_tabs, while newer clients keep both.
    // Wire `chords` MUST still include search_tabs (and toggle_unread beside ctrl+u)
    // so older macOS chords-capable clients do not fall back against lossy Config::keys.
    let (_dir, _path, keybindings) = with_file("open_daily = \"ctrl+shift+a\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["open_daily"], ["ctrl+shift+a"]);
    assert_eq!(keybindings.bindings["search_tabs"], ["cmd+shift+a"]);
    let wire = serde_json::to_value(&keybindings).unwrap();
    assert_eq!(
        wire["chords"]["search_tabs"],
        serde_json::json!(["cmd+shift+a"])
    );
    let legacy = keybindings.legacy_bindings();
    assert_eq!(legacy["open_daily"], ["mod+shift+a"]);
    assert!(legacy["search_tabs"].is_empty());

    let (_dir, _path, keybindings) = with_file("open_daily = \"ctrl+u\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["toggle_unread"], ["cmd+u"]);
    let wire = serde_json::to_value(&keybindings).unwrap();
    assert_eq!(
        wire["chords"]["toggle_unread"],
        serde_json::json!(["cmd+u"])
    );
}

#[test]
fn previous_and_next_tab_rebind_and_displace_yielding_split_pane_defaults() {
    let defaults = Keybindings::default().bindings;
    assert!(defaults["previous_tab"].is_empty());
    assert!(defaults["next_tab"].is_empty());
    assert_eq!(defaults["focus_left_pane"], ["cmd+alt+arrowleft"]);
    assert_eq!(defaults["focus_right_pane"], ["cmd+alt+arrowright"]);

    // Binding previous_tab/next_tab to cmd+alt+arrowleft/right yields the split-pane defaults cleanly.
    let (_dir, _path, keybindings) =
        with_file("previous_tab = \"cmd+alt+arrowleft\"\nnext_tab = \"cmd+alt+arrowright\"\n");
    assert!(keybindings.errors.is_empty(), "{:?}", keybindings.errors);
    assert_eq!(keybindings.bindings["previous_tab"], ["cmd+alt+arrowleft"]);
    assert_eq!(keybindings.bindings["next_tab"], ["cmd+alt+arrowright"]);
    assert!(keybindings.bindings["focus_left_pane"].is_empty());
    assert!(keybindings.bindings["focus_right_pane"].is_empty());

    // Chords-only actions stay empty in legacy_bindings() so older clients do not lose overrides.
    let legacy = keybindings.legacy_bindings();
    assert!(legacy["previous_tab"].is_empty());
    assert!(legacy["next_tab"].is_empty());
}
