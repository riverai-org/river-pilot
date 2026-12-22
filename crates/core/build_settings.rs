//! Settings a build takes from its environment, so no deployment's values are
//! committed. Each name in `SETTINGS` is the process environment's value if
//! set, else the repository root's `.env.local`, else its `.env` (both
//! gitignored), else empty, and reaches the crate as `env!("<name>")`.
//!
//! `crates/core/build.rs` resolves them; `apps/desktop/src-tauri/build.rs`
//! includes this file too, for the sign-ins the desktop's own commands
//! follow (`sign_in_cfgs`).

use std::{collections::BTreeMap, env, fs, path::PathBuf};

/// A setting's check: what form it expected, never the value, which may be
/// a credential.
type Check = fn(&str) -> Result<(), &'static str>;

/// Each setting, with the check a value must pass.
const SETTINGS: &[(&str, Check)] = &[
    // The sign-ins to a vendor's own account a build offers, beside API
    // keys (`SIGN_INS`): none unless named.
    ("RIVER_PILOT_PROVIDER_SIGNIN", provider_sign_in),
    // The Mixpanel project the desktop app's usage analytics report to: none
    // unless named, and then the app reports nothing.
    ("RIVER_PILOT_MIXPANEL_TOKEN", mixpanel_token),
];

/// Prints each setting for Cargo and returns them by name, empty when unset.
/// Fails the build on a value the crate could not use.
pub fn emit() -> BTreeMap<&'static str, String> {
    let root = root();
    // Only files that exist are watched: Cargo reruns a build script on every
    // build while a watched path is missing.
    let files: Vec<String> = [".env.local", ".env"]
        .iter()
        .map(|name| root.join(name))
        .filter_map(|path| {
            let text = fs::read_to_string(&path).ok()?;
            println!("cargo:rerun-if-changed={}", path.display());
            Some(text)
        })
        .collect();
    let mut resolved = BTreeMap::new();
    for &(name, check) in SETTINGS {
        println!("cargo:rerun-if-env-changed={name}");
        let value = env::var(name)
            .ok()
            .or_else(|| files.iter().find_map(|text| dotenv_value(text, name)));
        let value = value.unwrap_or_default();
        let value = value.trim();
        if value.chars().any(char::is_control) {
            panic!("build setting {name}: must be one line of printable text");
        }
        if !value.is_empty()
            && let Err(problem) = check(value)
        {
            panic!("build setting {name}: {problem}");
        }
        println!("cargo:rustc-env={name}={value}");
        resolved.insert(name, value.to_owned());
    }
    resolved
}

/// The repository root: the nearest directory above the crate being built
/// that holds `Cargo.lock`.
fn root() -> PathBuf {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    manifest
        .ancestors()
        .find(|directory| directory.join("Cargo.lock").is_file())
        .unwrap_or(&manifest)
        .to_owned()
}

/// `name`'s value in a `.env` file: the last `NAME=value` or
/// `export NAME=value` line, without surrounding quotes. Blank lines and `#`
/// comments are skipped.
fn dotenv_value(text: &str, name: &str) -> Option<String> {
    let value = text
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let line = line.strip_prefix("export ").unwrap_or(line);
            let (key, value) = line.split_once('=')?;
            (!line.starts_with('#') && key.trim() == name).then_some(value.trim())
        })
        .next_back()?;
    let quoted = value.len() >= 2
        && (value.starts_with('"') && value.ends_with('"')
            || value.starts_with('\'') && value.ends_with('\''));
    Some(if quoted {
        value[1..value.len() - 1].to_owned()
    } else {
        value.to_owned()
    })
}

/// Each vendor sign-in `RIVER_PILOT_PROVIDER_SIGNIN` can name: the name, the preset
/// file it compiles in, and the `cfg` it sets for the code only that sign-in
/// uses.
pub const SIGN_INS: &[(&str, &str, &str)] = &[
    // ChatGPT sign-in: its own driver (`crate::chatgpt`), the `chatgpt` tool
    // and the desktop's ChatGPT commands.
    ("openai", "chatgpt", "river_pilot_chatgpt_sign_in"),
];

/// `RIVER_PILOT_PROVIDER_SIGNIN`: empty, or a comma list of `SIGN_INS` names.
pub fn provider_sign_in(value: &str) -> Result<(), &'static str> {
    if value
        .split(',')
        .map(str::trim)
        .all(|name| SIGN_INS.iter().any(|(known, ..)| *known == name))
    {
        Ok(())
    } else {
        Err("must name only openai")
    }
}

/// `RIVER_PILOT_MIXPANEL_TOKEN`: empty, or a Mixpanel project token.
pub fn mixpanel_token(value: &str) -> Result<(), &'static str> {
    if value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err("must be a Mixpanel project token: 32 hex digits")
    }
}

/// Whether `value`, `RIVER_PILOT_PROVIDER_SIGNIN` as checked, names the sign-in
/// `name`.
pub fn signs_in(value: &str, name: &str) -> bool {
    value.split(',').map(str::trim).any(|item| item == name)
}

/// Whether the preset file `stem` (`presets/<stem>.toml`) is compiled in: a
/// sign-in's preset only when `value` names that sign-in, any other always.
pub fn preset_included(value: &str, stem: &str) -> bool {
    SIGN_INS
        .iter()
        .find(|(_, preset, _)| *preset == stem)
        .is_none_or(|(name, ..)| signs_in(value, name))
}

/// Declares each sign-in's `cfg` and sets those `value` names.
pub fn sign_in_cfgs(value: &str) {
    for (name, _, cfg) in SIGN_INS {
        println!("cargo::rustc-check-cfg=cfg({cfg})");
        if signs_in(value, name) {
            println!("cargo:rustc-cfg={cfg}");
        }
    }
}
