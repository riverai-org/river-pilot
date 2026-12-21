use river_pilot_core::config::{ChatTextDirection, load, patch_file};
use serde_json::json;

#[test]
fn defaults_to_ltr_without_creating_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let config = load(&path).unwrap();
    assert_eq!(config.chat_direction.mode, ChatTextDirection::Ltr);
    assert!(!path.exists());
    assert!(!dir.path().join("chat-direction.toml").exists());
}

#[test]
fn persists_direction_without_changing_legacy_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let typography = dir.path().join("chat.toml");
    let sidecar = dir.path().join("chat-direction.toml");
    fs_err::write(&path, "[editor]\nfontSize = 12.5\nlineHeight = 1.25\n").unwrap();
    fs_err::write(&typography, "fontSize = 16.0\n").unwrap();
    let original = fs_err::read(&path).unwrap();
    let original_typography = fs_err::read(&typography).unwrap();

    for (mode, expected) in [
        (ChatTextDirection::Rtl, "rtl"),
        (ChatTextDirection::Auto, "auto"),
        (ChatTextDirection::Ltr, "ltr"),
    ] {
        let config = patch_file(&path, json!({"chatDirection": {"mode": expected}})).unwrap();
        assert_eq!(config.chat_direction.mode, mode);
        assert_eq!(load(&path).unwrap().chat_direction.mode, mode);
        assert_eq!(json!(config)["chatDirection"]["mode"], expected);
        assert_eq!(fs_err::read(&path).unwrap(), original);
        assert_eq!(fs_err::read(&typography).unwrap(), original_typography);
    }
    assert_eq!(fs_err::read_to_string(sidecar).unwrap(), "mode = \"ltr\"\n");

    for invalid in [
        json!({"mode": "right"}),
        json!({"mode": ""}),
        json!({"unknown": true}),
    ] {
        assert!(patch_file(&path, json!({"chatDirection": invalid})).is_err());
        assert_eq!(
            load(&path).unwrap().chat_direction.mode,
            ChatTextDirection::Ltr
        );
    }
}

#[test]
fn invalid_sidecar_is_reported_without_changing_main_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original = "[editor]\nfontSize = 12.5\nlineHeight = 1.25\n";
    fs_err::write(&path, original).unwrap();
    fs_err::write(dir.path().join("chat-direction.toml"), "mode = 'right'\n").unwrap();

    let error = format!("{:#}", load(&path).unwrap_err());
    assert!(error.contains("chat-direction.toml"), "{error}");
    assert_eq!(fs_err::read_to_string(&path).unwrap(), original);
}
