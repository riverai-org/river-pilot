//! Keyboard shortcuts: the defaults in the frontend's `src/keybindings.json`,
//! overridden by `keybindings.toml` beside `config.toml`. Each line of the
//! file maps an action to a chord or a list of chords:
//!
//! ```toml
//! send = ["cmd+enter"]
//! newline = "enter"
//! stop = ""
//! ```
//!
//! A bad entry keeps its action's default and adds a message to
//! [`Keybindings::errors`] naming the file and line.
#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::LazyLock,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use tracing::warn;

#[derive(Debug, Deserialize)]
pub struct Action {
    pub scope: Scope,
    pub label: String,
    pub keys: Vec<String>,
    /// Its default chords give way to any override that already uses them.
    #[serde(default)]
    pub yields: bool,
    /// Its chords end in `{n}` for the digits 1–9.
    #[serde(default)]
    pub numbered: bool,
}

/// Where an action's keys are read. An `app` shortcut works anywhere and a
/// `menu` shortcut is a native menu accelerator, so neither may share a
/// chord with any other action; the rest only conflict within their own
/// scope.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    App,
    Menu,
    Message,
    Plan,
    Daily,
}

pub static ACTIONS: LazyLock<BTreeMap<String, Action>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../apps/desktop/src/keybindings.json"))
        .expect("keybindings.json parses")
});

/// The actions builds older than `keybindings.toml` accept in `config.toml`
/// `[keys]`. Their clients also read these, plus `open_instructions`, from
/// `Config::keys`. Remove with `Config::keys` once no supported build
/// predates `Config::keybindings`.
const LEGACY_ACTIONS: &[&str] = &[
    "cycle_effort",
    "cycle_context",
    "model_palette",
    "new_thread",
    "new_thread_dialog",
    "select_thread",
    "move_thread_up",
    "move_thread_down",
    "stop",
    "focus_composer",
    "toggle_mirror",
    "toggle_sidebar",
    "toggle_record",
    "open_work_log",
    "open_plans",
    "open_needs",
    "open_prs",
    "open_daily",
    "open_scratchpad",
    "open_search",
];

/// Actions added after clients started reading `chords` (so builds that fall
/// back to `bindings` do not recognize them). Leaving them empty in
/// `legacy_bindings()` ensures they never reserve a `mod` slot and displace an
/// older client's existing `ctrl` override.
const CHORDS_ONLY_ACTIONS: &[&str] = &[
    "go_to_tab",
    "search_tabs",
    "close_other_tabs",
    "toggle_unread",
    "previous_tab",
    "next_tab",
];

/// Yielding defaults added after clients started reading `chords` (so pre-change
/// `chords`-capable clients lack `yields: true` for them). When untouched and an
/// explicit `ctrl` override collides on Linux/Windows (`cmd` == `ctrl`), omitting
/// them from wire `chords` lets older clients fall back to their unbound default
/// instead of stealing the override, while newer clients resolve locally per
/// platform. Actions that older `chords` clients already mark `yields: true`
/// (`search_tabs`, `toggle_unread`) stay in wire `chords` so older macOS clients
/// do not fall back against lossy `Config::keys`. Drop once no supported desktop
/// client predates `go_to_tab.yields`.
const DEFERRED_YIELDING_ACTIONS: &[&str] = &["go_to_tab"];

const NAMED_KEYS: &[&str] = &[
    "enter",
    "tab",
    "escape",
    "backspace",
    "delete",
    "space",
    "arrowup",
    "arrowdown",
    "arrowleft",
    "arrowright",
    "home",
    "end",
    "pageup",
    "pagedown",
    "{n}",
];

/// The effective shortcut table: every action with its chords, in canonical
/// form, and every problem found reading the overrides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keybindings {
    pub bindings: BTreeMap<String, Vec<String>>,
    pub errors: Vec<String>,
    /// Untouched yielding defaults in [`DEFERRED_YIELDING_ACTIONS`] whose chords
    /// share a Linux/Windows platform chord (`cmd` == `ctrl`) with an explicit
    /// `ctrl` override. Omitted from wire `chords` so older `chords`-capable
    /// clients lacking `yields` on the action fall back to their own unbound
    /// default instead of stealing the override, while newer clients resolve
    /// locally per platform (keeping Command on macOS and yielding on
    /// Linux/Windows).
    deferred_chords: BTreeSet<String>,
}

/// Clients get the table as `chords`, and as `bindings` in the spelling of
/// builds that read `ctrl` as Command: those builds take `cmd` or `ctrl` in
/// a native menu shortcut for Alt. Drop `bindings` once no supported client
/// predates `chords`.
impl Serialize for Keybindings {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            chords: BTreeMap<&'a String, &'a Vec<String>>,
            bindings: BTreeMap<String, Vec<String>>,
            errors: &'a [String],
        }
        let chords = self
            .bindings
            .iter()
            .filter(|(action, _)| !self.deferred_chords.contains(action.as_str()))
            .collect();
        Wire {
            chords,
            bindings: self.legacy_bindings(),
            errors: &self.errors,
        }
        .serialize(serializer)
    }
}

impl Default for Keybindings {
    fn default() -> Self {
        Self {
            bindings: defaults(),
            errors: Vec::new(),
            deferred_chords: BTreeSet::new(),
        }
    }
}

impl Keybindings {
    /// The first chord of each bound legacy action, as older clients read
    /// `Config::keys`.
    pub fn legacy_keys(&self) -> BTreeMap<String, String> {
        let bindings = self.legacy_bindings();
        LEGACY_ACTIONS
            .iter()
            .chain(&["open_instructions"])
            .filter_map(|action| {
                let chord = bindings.get(*action)?.first()?;
                Some(((*action).to_owned(), legacy_chord(chord)))
            })
            .collect()
    }

    /// The table as builds that read `ctrl` as Command spell it: `cmd` and
    /// `ctrl` both become `mod`. Such a build matches a shifted key under
    /// either of its characters and prefers the action spelled as the
    /// reported one, so a `ctrl` chord is left out when any way of pressing
    /// its `mod` spelling is already taken in an overlapping scope; it would
    /// otherwise take over the Command chord there. Command chords stay as
    /// they are, distinct spellings included.
    pub fn legacy_bindings(&self) -> BTreeMap<String, Vec<String>> {
        let control = |chord: &&String| split(chord).0.split('+').any(|part| part == "ctrl");
        let mut bindings: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut taken: Vec<(Scope, String)> = Vec::new();
        for ctrl in [false, true] {
            for (action, keys) in &self.bindings {
                let scope = ACTIONS[action].scope;
                let spelled = bindings.entry(action.clone()).or_default();
                if CHORDS_ONLY_ACTIONS.contains(&action.as_str()) {
                    continue;
                }
                for chord in keys.iter().filter(|chord| control(chord) == ctrl) {
                    let chord = legacy_spelling(chord);
                    let pressed = spellings(&chord);
                    if ctrl
                        && pressed.iter().any(|each| {
                            taken
                                .iter()
                                .any(|(other, used)| used == each && overlap(*other, scope))
                        })
                    {
                        continue;
                    }
                    taken.extend(pressed.into_iter().map(|each| (scope, each)));
                    spelled.push(chord);
                }
            }
        }
        bindings
    }
}

/// Each US punctuation and digit key's character and the character it types
/// with Shift. Clients match a chord with Shift on such a key under either.
const SHIFTED: &[(&str, &str)] = &[
    ("`", "~"),
    ("1", "!"),
    ("2", "@"),
    ("3", "#"),
    ("4", "$"),
    ("5", "%"),
    ("6", "^"),
    ("7", "&"),
    ("8", "*"),
    ("9", "("),
    ("0", ")"),
    ("-", "_"),
    ("=", "+"),
    ("[", "{"),
    ("]", "}"),
    ("\\", "|"),
    (";", ":"),
    ("'", "\""),
    (",", "<"),
    (".", ">"),
    ("/", "?"),
];

/// Every chord a client takes `chord` for: each digit `{n}` stands for, and
/// with Shift, a punctuation or digit key's other character.
fn spellings(chord: &str) -> Vec<String> {
    let mut pressed = Vec::new();
    for each in expand(chord) {
        let (modifiers, key) = split(&each);
        let other = modifiers
            .split('+')
            .any(|part| part == "shift")
            .then(|| {
                SHIFTED.iter().find_map(|&(plain, shifted)| {
                    (key == plain)
                        .then_some(shifted)
                        .or((key == shifted).then_some(plain))
                })
            })
            .flatten();
        if let Some(other) = other {
            pressed.push(format!("{modifiers}+{other}"));
        }
        pressed.push(each);
    }
    pressed
}

/// A canonical chord in the spelling of builds that read `ctrl` as Command:
/// `cmd` and `ctrl` become one `mod`.
fn legacy_spelling(chord: &str) -> String {
    let (modifiers, key) = split(chord);
    let mut parts = Vec::new();
    for modifier in modifiers.split('+').filter(|part| !part.is_empty()) {
        match modifier {
            "cmd" | "ctrl" if parts.first() == Some(&"mod") => {}
            "cmd" | "ctrl" => parts.insert(0, "mod"),
            other => parts.push(other),
        }
    }
    parts.push(key);
    parts.join("+")
}

/// A canonical chord's modifiers, joined by `+`, and its key.
fn split(chord: &str) -> (&str, &str) {
    if chord == "+" {
        return ("", "+");
    }
    if let Some(modifiers) = chord.strip_suffix("++") {
        return (modifiers, "+");
    }
    chord.rsplit_once('+').unwrap_or(("", chord))
}

/// A canonical chord as builds older than `keybindings.toml` spell it.
fn legacy_chord(chord: &str) -> String {
    match chord.rsplit_once('+') {
        Some((modifiers, "space")) => format!("{modifiers}+ "),
        None if chord == "space" => " ".to_owned(),
        _ => chord.to_owned(),
    }
}

/// The part of a Settings `keys` patch that builds older than
/// `keybindings.toml` read back from `config.toml` `[keys]`: each legacy
/// action's first chord, or `null` to drop it.
pub(crate) fn rollback_keys(patch: &Value) -> serde_json::Map<String, Value> {
    let Value::Object(patch) = patch else {
        return serde_json::Map::new();
    };
    patch
        .iter()
        .filter(|(action, _)| LEGACY_ACTIONS.contains(&action.as_str()))
        .map(|(action, value)| {
            let legacy = match value {
                Value::Null => Value::Null,
                value => Value::String(
                    entry(action, value)
                        .ok()
                        .and_then(|keys| keys.first().map(|chord| legacy_chord(chord)))
                        .unwrap_or_default(),
                ),
            };
            (action.clone(), legacy)
        })
        .collect()
}

pub fn file(config_path: &Path) -> PathBuf {
    config_path.with_file_name("keybindings.toml")
}

fn defaults() -> BTreeMap<String, Vec<String>> {
    ACTIONS
        .iter()
        .map(|(name, action)| (name.clone(), action.keys.clone()))
        .collect()
}

struct Override {
    keys: Vec<String>,
    source: String,
}

/// Reads `keybindings.toml` beside `config_path` over the legacy
/// `config.toml` `[keys]` table. Never fails: every problem is an entry in
/// [`Keybindings::errors`] and the affected actions keep their defaults.
pub fn load(config_path: &Path, legacy: &BTreeMap<String, String>) -> Keybindings {
    let path = file(config_path);
    let mut overrides = BTreeMap::new();
    let mut errors = Vec::new();
    for (action, text) in legacy {
        let source = format!("{} [keys] {action}", config_path.display());
        match entry(action, &Value::String(text.clone())) {
            Ok(keys) => {
                overrides.insert(action.clone(), Override { keys, source });
            }
            Err(error) => errors.push(format!("{source}: {error:#}")),
        }
    }
    match fs_err::read_to_string(&path) {
        Ok(text) => parse(&path, &text, &mut overrides, &mut errors),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => errors.push(format!("{error:#}")),
    }
    let (bindings, deferred_chords) = resolve(overrides, &mut errors);
    for error in &errors {
        warn!(%error, "keybinding not applied");
    }
    Keybindings {
        bindings,
        errors,
        deferred_chords,
    }
}

fn parse(
    path: &Path,
    text: &str,
    overrides: &mut BTreeMap<String, Override>,
    errors: &mut Vec<String>,
) {
    let line = |offset: usize| text[..offset.min(text.len())].matches('\n').count() + 1;
    let document = match toml_edit::Document::parse(text) {
        Ok(document) => document,
        Err(error) => {
            let at = error.span().map_or(1, |span| line(span.start));
            errors.push(format!(
                "{}:{at}: {}",
                path.display(),
                error.message().trim()
            ));
            return;
        }
    };
    let table = document.as_table();
    for (action, item) in table.iter() {
        let at = table
            .get_key_value(action)
            .and_then(|(key, _)| key.span())
            .map_or(1, |span| line(span.start));
        let source = format!("{}:{at}", path.display());
        let value = match item.as_value() {
            Some(toml_edit::Value::String(text)) => Value::String(text.value().clone()),
            Some(toml_edit::Value::Array(array)) => Value::Array(
                array
                    .iter()
                    .map(|chord| {
                        chord
                            .as_str()
                            .map_or(Value::Null, |text| Value::String(text.to_owned()))
                    })
                    .collect(),
            ),
            _ => Value::Null,
        };
        match entry(action, &value) {
            Ok(keys) => {
                overrides.insert(action.to_owned(), Override { keys, source });
            }
            Err(error) => errors.push(format!("{source}: {error:#}")),
        }
    }
}

/// One action's chords from a string or a list of strings; `""` and `[]`
/// unbind it.
fn entry(action: &str, value: &Value) -> Result<Vec<String>> {
    let Some(action_def) = ACTIONS.get(action) else {
        bail!(
            "unknown action \"{action}\"; the actions are listed in River Pilot's docs/keyboard-shortcuts.md"
        );
    };
    let texts = match value {
        Value::String(text) => vec![text.as_str()],
        Value::Array(values) => values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .with_context(|| format!("{action} must be a chord or a list of chords"))
            })
            .collect::<Result<_>>()?,
        _ => bail!("{action} must be a chord string or a list of chord strings"),
    };
    let numbered = action_def.numbered;
    let menu = action_def.scope == Scope::Menu;
    if menu && texts.iter().filter(|text| !text.is_empty()).count() > 1 {
        bail!("{action} is a native menu shortcut and takes one chord");
    }
    let mut keys = Vec::new();
    for text in texts.into_iter().filter(|text| !text.is_empty()) {
        let chord = chord(text).with_context(|| format!("{action} = \"{text}\""))?;
        if chord.ends_with("{n}") != numbered {
            if numbered {
                bail!("{action} = \"{text}\": the chord must end in {{n}}, such as \"cmd+{{n}}\"");
            }
            bail!("{action} = \"{text}\": only select_thread and go_to_tab take {{n}}");
        }
        if menu && accelerator(&chord).is_none() {
            bail!("{action} = \"{text}\": the native menu cannot show this chord");
        }
        if !keys.contains(&chord) {
            keys.push(chord);
        }
    }
    Ok(keys)
}

/// The canonical form of a chord such as `Cmd+Shift+K`: lowercase, the
/// modifiers `cmd`, `ctrl`, `shift`, `alt` in that order, then the key.
/// `cmd` is the Command key (`mod` and `command` mean the same) and `ctrl`
/// the Control key (`control`). Away from macOS, both are Control.
pub fn chord(text: &str) -> Result<String> {
    let lower = text.to_lowercase();
    let (modifiers, key) = if lower == "+" {
        ("", "+")
    } else if let Some(modifiers) = lower.strip_suffix("++") {
        (modifiers, "+")
    } else {
        lower.rsplit_once('+').unwrap_or(("", lower.as_str()))
    };
    let (mut command, mut control, mut shift, mut alt) = (false, false, false, false);
    for modifier in modifiers.split('+').filter(|part| !part.is_empty()) {
        let flag = match modifier.trim() {
            "mod" | "cmd" | "command" => &mut command,
            "ctrl" | "control" => &mut control,
            "shift" => &mut shift,
            "alt" | "option" | "opt" => &mut alt,
            other => bail!("unknown modifier \"{other}\"; use cmd, ctrl, shift, or alt"),
        };
        if *flag {
            bail!("\"{modifier}\" appears twice");
        }
        *flag = true;
    }
    let key = match key {
        " " => "space",
        "esc" => "escape",
        "return" => "enter",
        "up" => "arrowup",
        "down" => "arrowdown",
        "left" => "arrowleft",
        "right" => "arrowright",
        key => key.trim(),
    };
    let function = key
        .strip_prefix('f')
        .and_then(|number| number.parse::<u8>().ok())
        .is_some_and(|number| (1..=12).contains(&number));
    if key.is_empty() {
        bail!("the chord has no key");
    }
    if key.chars().count() != 1 && !NAMED_KEYS.contains(&key) && !function {
        bail!("unknown key \"{key}\"");
    }
    let mut parts = Vec::new();
    if command {
        parts.push("cmd");
    }
    if control {
        parts.push("ctrl");
    }
    if shift {
        parts.push("shift");
    }
    if alt {
        parts.push("alt");
    }
    parts.push(key);
    Ok(parts.join("+"))
}

/// Applies `overrides` to the defaults, drops a `yields` action's default
/// chords that an override already uses, then returns every override that
/// shares a chord with another action in an overlapping scope to its
/// default, so each event still reaches exactly one action. Chords are
/// compared as spelled: clients match a shifted US key under either of its
/// characters (`cmd+shift+/` and `cmd+shift+?` are ⌘? to them), and when
/// both spellings are bound to different actions the one spelled as the
/// reported character wins there, as it did in builds that matched a chord
/// literally. Treating the spellings as one chord here would reset such
/// bindings on upgrade.
fn resolve(
    mut overrides: BTreeMap<String, Override>,
    errors: &mut Vec<String>,
) -> (BTreeMap<String, Vec<String>>, BTreeSet<String>) {
    let mut bindings = defaults();
    for (action, entry) in &overrides {
        bindings.insert(action.clone(), entry.keys.clone());
    }
    let taken: BTreeSet<String> = overrides
        .values()
        .flat_map(|entry| entry.keys.iter().flat_map(|chord| expand(chord)))
        .collect();
    for (name, action) in ACTIONS.iter() {
        if action.yields && !overrides.contains_key(name) {
            let keys = action
                .keys
                .iter()
                .filter(|chord| expand(chord).iter().all(|each| !taken.contains(each)))
                .cloned()
                .collect();
            bindings.insert(name.clone(), keys);
        }
    }
    while let Some((chord, first, second)) = conflict(&bindings, &overrides) {
        let sources =
            [&first, &second].map(|action| overrides.get(action).map(|entry| entry.source.clone()));
        let message = match &sources {
            [Some(source), Some(other)] => format!(
                "{source}: {first} and {second} (at {other}) both use \"{chord}\"; both keep their defaults"
            ),
            [Some(source), None] => format!(
                "{source}: {first} uses \"{chord}\", the default for {second}; {first} keeps its default. Set {second} = \"\" to free the chord"
            ),
            [None, Some(source)] => format!(
                "{source}: {second} uses \"{chord}\", the default for {first}; {second} keeps its default. Set {first} = \"\" to free the chord"
            ),
            [None, None] => unreachable!("conflict only reports a pair with an override"),
        };
        errors.push(message);
        for action in [&first, &second] {
            if overrides.remove(action).is_some() {
                bindings.insert(action.clone(), ACTIONS[action].keys.clone());
            }
        }
    }
    let mut deferred_chords = BTreeSet::new();
    for (name, action) in ACTIONS.iter() {
        if !action.yields
            || overrides.contains_key(name)
            || !DEFERRED_YIELDING_ACTIONS.contains(&name.as_str())
        {
            continue;
        }
        let Some(effective) = bindings.get(name) else {
            continue;
        };
        if effective.is_empty() {
            continue;
        }
        let default_platform: BTreeSet<String> = effective
            .iter()
            .flat_map(|chord| spellings(&legacy_spelling(chord)))
            .collect();
        let collides_on_non_mac = overrides.iter().any(|(other, entry)| {
            overlap(action.scope, ACTIONS[other].scope)
                && entry.keys.iter().any(|chord| {
                    spellings(&legacy_spelling(chord))
                        .iter()
                        .any(|each| default_platform.contains(each))
                })
        });
        if collides_on_non_mac {
            deferred_chords.insert(name.clone());
        }
    }
    (bindings, deferred_chords)
}

fn conflict(
    bindings: &BTreeMap<String, Vec<String>>,
    overrides: &BTreeMap<String, Override>,
) -> Option<(String, String, String)> {
    let mut seen: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for (action, keys) in bindings {
        for chord in keys.iter().flat_map(|chord| expand(chord)) {
            seen.entry(chord).or_default().push(action);
        }
    }
    for (chord, actions) in seen {
        for (index, first) in actions.iter().enumerate() {
            for second in &actions[index + 1..] {
                let overlap = overlap(ACTIONS[*first].scope, ACTIONS[*second].scope);
                if overlap && (overrides.contains_key(*first) || overrides.contains_key(*second)) {
                    return Some((chord, (*first).to_owned(), (*second).to_owned()));
                }
            }
        }
    }
    None
}

/// Whether shortcuts in scopes `a` and `b` can see the same key event: when
/// the scopes are equal, or when either works everywhere.
fn overlap(a: Scope, b: Scope) -> bool {
    let global = |scope| matches!(scope, Scope::App | Scope::Menu);
    a == b || global(a) || global(b)
}

fn expand(chord: &str) -> Vec<String> {
    match chord.strip_suffix("{n}") {
        Some(modifiers) => (1..=9).map(|n| format!("{modifiers}{n}")).collect(),
        None => vec![chord.to_owned()],
    }
}

/// The native menu accelerator for a canonical chord, or `None` when the
/// menu cannot show it: the menu takes ASCII letters and digits, the US
/// punctuation keys, and the named keys.
pub fn accelerator(chord: &str) -> Option<String> {
    let (modifiers, key) = split(chord);
    let key = match key {
        "+" => return None,
        "{n}" => return None,
        "enter" => "Enter".to_owned(),
        "tab" => "Tab".to_owned(),
        "escape" => "Escape".to_owned(),
        "backspace" => "Backspace".to_owned(),
        "delete" => "Delete".to_owned(),
        "space" => "Space".to_owned(),
        "arrowup" => "ArrowUp".to_owned(),
        "arrowdown" => "ArrowDown".to_owned(),
        "arrowleft" => "ArrowLeft".to_owned(),
        "arrowright" => "ArrowRight".to_owned(),
        "home" => "Home".to_owned(),
        "end" => "End".to_owned(),
        "pageup" => "PageUp".to_owned(),
        "pagedown" => "PageDown".to_owned(),
        key if key.len() == 1
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "`\\[],=-.';/".contains(c)) =>
        {
            key.to_uppercase()
        }
        key if key
            .strip_prefix('f')
            .is_some_and(|number| number.parse::<u8>().is_ok()) =>
        {
            key.to_uppercase()
        }
        _ => return None,
    };
    let mut parts = Vec::new();
    for modifier in modifiers.split('+').filter(|part| !part.is_empty()) {
        parts.push(match modifier {
            // `mod` is Command as a host from before `ctrl` meant Control
            // spells it.
            "cmd" | "mod" => "CmdOrCtrl",
            "ctrl" => "Control",
            "shift" => "Shift",
            "alt" => "Alt",
            _ => return None,
        });
    }
    parts.push(&key);
    Some(parts.join("+"))
}

/// A validated change to `keybindings.toml`, not yet written.
pub(crate) struct Edit {
    path: PathBuf,
    previous: Option<String>,
    text: String,
}

impl Edit {
    pub(crate) fn write(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            fs_err::create_dir_all(parent)?;
        }
        crate::config::replace_file(&self.path, &self.text)
    }

    /// Puts back the file this edit replaced, after a later step of the same
    /// save failed.
    pub(crate) fn undo(&self) {
        let undone = match &self.previous {
            Some(text) => crate::config::replace_file(&self.path, text),
            None => fs_err::remove_file(&self.path).map_err(Into::into),
        };
        if let Err(error) = undone {
            warn!(path = %self.path.display(), "restoring keybindings.toml: {error:#}");
        }
    }
}

/// Validates `patch` (`action` to a chord, `""` to unbind, or `null` for the
/// default) and renders `keybindings.toml` with it, keeping the file's
/// comments.
pub(crate) fn patch(config_path: &Path, patch: Value) -> Result<Edit> {
    let path = file(config_path);
    let Value::Object(patch) = patch else {
        bail!("keys must be a table of action to chord");
    };
    let previous = match fs_err::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let mut document: toml_edit::DocumentMut = previous
        .as_deref()
        .unwrap_or("# River Pilot keyboard shortcuts: action = \"chord\" or [\"chord\", ...]. Unset actions use the defaults in River Pilot's docs/keyboard-shortcuts.md.\n")
        .parse()
        .with_context(|| format!("parsing {}", path.display()))?;
    for (action, value) in patch {
        if value.is_null() {
            document.remove(&action);
            continue;
        }
        entry(&action, &value).with_context(|| format!("keys.{action} rejected"))?;
        document[action.as_str()] = match value {
            Value::String(chord) => toml_edit::value(chord),
            Value::Array(chords) => toml_edit::value(
                chords
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<toml_edit::Array>(),
            ),
            _ => unreachable!("entry accepts only strings and lists"),
        };
    }
    Ok(Edit {
        path,
        previous,
        text: document.to_string(),
    })
}
