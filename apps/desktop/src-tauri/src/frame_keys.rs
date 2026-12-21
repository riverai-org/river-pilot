#![cfg_attr(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    allow(dead_code)
)]
//! Keys pressed while the keyboard is in an HTML file's preview. The page
//! shows in a frame that may run no scripts (`HtmlPreview.tsx`), and WebKit
//! runs no event listener on a node of such a frame, not even one the window
//! adds, so the window never hears a key pressed there. The web view hears
//! it natively: a key press with the modifiers of a chord bound to
//! `quote_selection` or `find_in_chat` (plus displaced menu chords off macOS)
//! ([`bind`]) goes to the window as [`EVENT`], once the page has had it, and
//! the window takes it only while the keyboard is in a preview frame
//! (`frameKeys.ts`), where its own listeners heard nothing. Nothing is added
//! to the page or changed in it.
//!
//! WebKit sends each key press to the page and, on both platforms, hands
//! one the page left unhandled back to the toolkit; River Pilot hears only those
//! ([`forward`]), once the page is done with the key. A chord the page acts
//! on itself, such as Space, which scrolls it, stays the page's. Hearing a
//! key before WebKit would tell the window first: the quote would move the
//! keyboard to the composer before the page had the key, which would then
//! go to the composer instead.
//!
//! On Linux, WebKitGTK gives GTK back each key press the page left
//! unhandled, which reaches the web view's handlers again; a handler that
//! runs after WebKit's own hears only those. On macOS, WebKit sends such a
//! key through the app again, and the web view passes it up the responder
//! chain to the view holding it, wry's, whose `keyDown:` River Pilot replaces
//! with one that hears it first.

use std::sync::{
    LazyLock,
    atomic::{AtomicBool, Ordering},
};

use parking_lot::RwLock;
use serde::Serialize;
use tauri::Emitter;
use tracing::error;

/// The event the window takes (`frameKeys.ts`).
pub const EVENT: &str = "river-pilot-frame-key";

/// Actions whose chords a key press must match to reach the window while a preview iframe has focus.
const ACTIONS: [&str; 7] = [
    "quote_selection",
    "find_in_chat",
    "go_to_tab",
    "previous_tab",
    "next_tab",
    "focus_left_pane",
    "focus_right_pane",
];

/// A key press as the window reads a `KeyboardEvent`'s fields: `key` is
/// what `KeyboardEvent.key` names, a character or a named key, as WebKit
/// names it; `code` is a letter or digit key's place on the keyboard
/// (`KeyA`, `Digit1`), which the window reads for a chord with Alt, and
/// empty for any other key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameKey {
    key: String,
    code: &'static str,
    meta_key: bool,
    ctrl_key: bool,
    shift_key: bool,
    alt_key: bool,
    repeat: bool,
    /// Set on Windows when `AcceleratorKeyPressed` marked the native event
    /// handled (`SetHandled(true)`) to suppress WebView2's built-in browser
    /// accelerator (such as `Ctrl+R` reload or `Ctrl+P` print), so the window
    /// dispatches the event once regardless of whether a preview iframe holds focus.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    handled: bool,
    /// True when the key press came from one of River Pilot's built-in browser
    /// tab windows (`browser.rs`), which is a separate native window from the
    /// main window so `document.activeElement` is not an iframe.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    from_browser: bool,
}

/// The modifiers a chord holds, as `keys.ts` reads them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Modifiers {
    command: bool,
    control: bool,
    shift: bool,
    alt: bool,
}

impl Modifiers {
    /// A chord's modifiers, spelled as `keybindings.toml` spells them:
    /// `cmd+shift+e`, with `+` itself as `cmd++`.
    fn of_chord(chord: &str) -> Modifiers {
        let lower = chord.to_lowercase();
        let modifiers = if lower == "+" {
            ""
        } else if let Some(modifiers) = lower.strip_suffix("++") {
            modifiers
        } else {
            lower
                .rsplit_once('+')
                .map_or("", |(modifiers, _)| modifiers)
        };
        let mut held = Modifiers::default();
        for modifier in modifiers.split('+') {
            match modifier.trim() {
                "mod" | "cmd" | "command" => held.command = true,
                "ctrl" | "control" => held.control = true,
                "shift" => held.shift = true,
                "alt" | "option" | "opt" => held.alt = true,
                _ => {}
            }
        }
        held
    }

    /// The modifiers as `macos` tells them apart: off a Mac there is no
    /// Command key, and Command and Control both mean Control.
    fn on(self, macos: bool) -> Modifiers {
        if macos {
            self
        } else {
            Modifiers {
                command: self.command || self.control,
                control: false,
                ..self
            }
        }
    }

    /// Whether these, a key press's modifiers, are one of `chords`'s, as
    /// `macos` tells them apart. The window matches the key itself
    /// (`keys.ts`).
    fn in_any(self, chords: &[Modifiers], macos: bool) -> bool {
        let held = self.on(macos);
        chords.iter().any(|chord| chord.on(macos) == held)
    }
}

fn action_chords(
    bindings: Option<&std::collections::BTreeMap<String, Vec<String>>>,
) -> Vec<Modifiers> {
    let mut chords = Vec::new();
    for name in ACTIONS {
        let configured: &[String] = match bindings {
            Some(map) => map.get(name).map(Vec::as_slice).unwrap_or(&[]),
            None => river_pilot_core::keybindings::ACTIONS
                .get(name)
                .map(|action| action.keys.as_slice())
                .unwrap_or(&[]),
        };
        for chord in configured {
            if chord.is_empty() {
                continue;
            }
            let modifiers = Modifiers::of_chord(chord);
            if !chords.contains(&modifiers) {
                chords.push(modifiers);
            }
        }
    }
    chords
}

/// The modifiers of each chord bound to [`ACTIONS`]: their defaults until the
/// window names the bindings in force.
static CHORDS: LazyLock<RwLock<Vec<Modifiers>>> =
    LazyLock::new(|| RwLock::new(action_chords(None)));

/// On Linux and Windows, where there is no native OS menu bar to intercept
/// accelerators while a preview frame has focus, also forward chords matching
/// any menu-scoped action (plus Ctrl+Q for Quit).
#[cfg(any(not(target_os = "macos"), test))]
fn menu_chords(
    bindings: Option<&std::collections::BTreeMap<String, Vec<String>>>,
) -> Vec<Modifiers> {
    let mut chords = vec![Modifiers {
        control: true,
        ..Modifiers::default()
    }];
    for (name, action) in river_pilot_core::keybindings::ACTIONS.iter() {
        if action.scope != river_pilot_core::keybindings::Scope::Menu {
            continue;
        }
        let configured = bindings
            .and_then(|map| map.get(name))
            .unwrap_or(&action.keys);
        for chord in configured {
            if chord.is_empty() {
                continue;
            }
            let modifiers = Modifiers::of_chord(chord);
            if !chords.contains(&modifiers) {
                chords.push(modifiers);
            }
        }
    }
    chords
}

#[cfg(any(not(target_os = "macos"), test))]
static MENU_CHORDS: LazyLock<RwLock<Vec<Modifiers>>> =
    LazyLock::new(|| RwLock::new(menu_chords(None)));

/// A complete keybinding chord (modifiers + key name) for native Windows
/// `AcceleratorKeyPressed` interception of displaced menu shortcuts.
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct MenuChord {
    modifiers: Modifiers,
    key: String,
}

#[cfg(any(target_os = "windows", test))]
impl MenuChord {
    fn parse(chord: &str) -> Option<Self> {
        let lower = chord.to_lowercase();
        let key = if lower == "+" || lower.ends_with("++") {
            "+"
        } else {
            lower.rsplit_once('+').map_or(lower.as_str(), |(_, k)| k)
        };
        let key = if key == " " { "space" } else { key.trim() };
        if key.is_empty() {
            return None;
        }
        Some(Self {
            modifiers: Modifiers::of_chord(chord),
            key: key.to_owned(),
        })
    }

    fn matches(&self, held: Modifiers, key: &str, code: &str) -> bool {
        if self.modifiers.on(false) != held.on(false) {
            return false;
        }
        // Only intercept accelerator chords (non-Shift modifier or function key)
        // so normal text entry is never swallowed.
        let is_function_key = key.starts_with('F')
            && key.len() >= 2
            && key[1..].bytes().all(|byte| byte.is_ascii_digit());
        if !(held.control || held.alt || held.command || is_function_key) {
            return false;
        }
        let actual = if held.alt
            && code.len() == 4
            && code.starts_with("Key")
            && code.as_bytes()[3].is_ascii_uppercase()
        {
            code[3..].to_ascii_lowercase()
        } else if key == " " {
            "space".to_owned()
        } else {
            key.to_lowercase()
        };
        if actual == self.key {
            return true;
        }
        if self.modifiers.shift
            && let Some(paired) = us_shift_pair(&self.key)
            && actual == paired
        {
            return true;
        }
        false
    }
}

#[cfg(any(target_os = "windows", test))]
fn us_shift_pair(key: &str) -> Option<&'static str> {
    match key {
        "`" => Some("~"),
        "~" => Some("`"),
        "1" => Some("!"),
        "!" => Some("1"),
        "2" => Some("@"),
        "@" => Some("2"),
        "3" => Some("#"),
        "#" => Some("3"),
        "4" => Some("$"),
        "$" => Some("4"),
        "5" => Some("%"),
        "%" => Some("5"),
        "6" => Some("^"),
        "^" => Some("6"),
        "7" => Some("&"),
        "&" => Some("7"),
        "8" => Some("*"),
        "*" => Some("8"),
        "9" => Some("("),
        "(" => Some("9"),
        "0" => Some(")"),
        ")" => Some("0"),
        "-" => Some("_"),
        "_" => Some("-"),
        "=" => Some("+"),
        "+" => Some("="),
        "[" => Some("{"),
        "{" => Some("["),
        "]" => Some("}"),
        "}" => Some("]"),
        "\\" => Some("|"),
        "|" => Some("\\"),
        ";" => Some(":"),
        ":" => Some(";"),
        "'" => Some("\""),
        "\"" => Some("'"),
        "," => Some("<"),
        "<" => Some(","),
        "." => Some(">"),
        ">" => Some("."),
        "/" => Some("?"),
        "?" => Some("/"),
        _ => None,
    }
}

/// Complete chords for all displaced menu-scoped actions plus `Ctrl+Q` on Windows.
#[cfg(any(target_os = "windows", test))]
fn menu_action_chords(
    bindings: Option<&std::collections::BTreeMap<String, Vec<String>>>,
) -> Vec<MenuChord> {
    let mut chords = Vec::new();
    if let Some(quit) = MenuChord::parse("ctrl+q") {
        chords.push(quit);
    }
    for (name, action) in river_pilot_core::keybindings::ACTIONS.iter() {
        if action.scope != river_pilot_core::keybindings::Scope::Menu {
            continue;
        }
        let configured = bindings
            .and_then(|map| map.get(name))
            .unwrap_or(&action.keys);
        for raw in configured {
            if let Some(parsed) = MenuChord::parse(raw)
                && !chords.contains(&parsed)
            {
                chords.push(parsed);
            }
        }
    }
    chords
}

#[cfg(any(target_os = "windows", test))]
static MENU_ACTION_CHORDS: LazyLock<RwLock<Vec<MenuChord>>> =
    LazyLock::new(|| RwLock::new(menu_action_chords(None)));

/// Whether the window has an active `river-pilot-frame-key` listener ready to
/// receive natively intercepted Windows menu chords. Stays `false` during
/// startup and startup failure (and after reload/unmount) so `bootstrap.ts`'s
/// DOM `Ctrl+Q` handler receives ordinary `keydown` events instead of having
/// `SetHandled(true)` swallow them.
static LISTENER_READY: AtomicBool = AtomicBool::new(false);

/// Updates whether the window's `river-pilot-frame-key` listener is attached.
pub fn set_listener_ready(ready: bool) {
    LISTENER_READY.store(ready, Ordering::Release);
}

#[cfg(target_os = "windows")]
fn is_listener_ready() -> bool {
    LISTENER_READY.load(Ordering::Acquire)
}

#[cfg(any(target_os = "windows", test))]
fn should_intercept_menu_chord(
    listener_ready: bool,
    chords: &[MenuChord],
    held: Modifiers,
    key: &str,
    code: &str,
) -> bool {
    listener_ready && matches_menu_chord(chords, held, key, code)
}

#[cfg(any(target_os = "windows", test))]
fn matches_menu_chord(chords: &[MenuChord], held: Modifiers, key: &str, code: &str) -> bool {
    chords.iter().any(|chord| chord.matches(held, key, code))
}

/// Takes the bindings in force, as `keybindings.toml` sets them: every
/// action's chords, by action.
pub fn bind(bindings: &std::collections::BTreeMap<String, Vec<String>>) {
    *CHORDS.write() = action_chords(Some(bindings));
    #[cfg(any(not(target_os = "macos"), test))]
    {
        *MENU_CHORDS.write() = menu_chords(Some(bindings));
    }
    #[cfg(any(target_os = "windows", test))]
    {
        *MENU_ACTION_CHORDS.write() = menu_action_chords(Some(bindings));
    }
}

impl FrameKey {
    fn new(key: String, code: &'static str, held: Modifiers, repeat: bool) -> FrameKey {
        Self::with_handled(key, code, held, repeat, false)
    }

    fn with_handled(
        key: String,
        code: &'static str,
        held: Modifiers,
        repeat: bool,
        handled: bool,
    ) -> FrameKey {
        FrameKey {
            key,
            code,
            meta_key: held.command,
            ctrl_key: held.control,
            shift_key: held.shift,
            alt_key: held.alt,
            repeat,
            handled,
            from_browser: false,
        }
    }

    fn with_from_browser(mut self, from_browser: bool) -> FrameKey {
        self.from_browser = from_browser;
        self
    }
}

/// A key press holding `held` (Command as `command`, the window's
/// `metaKey`), when it could be one of the bound chords, with the
/// `KeyboardEvent.key` and `code` that `named` reads only then: most
/// presses go no further than their modifiers.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn wanted(
    held: Modifiers,
    repeat: bool,
    named: impl FnOnce() -> Option<(String, &'static str)>,
) -> Option<FrameKey> {
    let matched = held.in_any(&CHORDS.read(), cfg!(target_os = "macos")) || {
        #[cfg(not(target_os = "macos"))]
        {
            held.in_any(&MENU_CHORDS.read(), false)
        }
        #[cfg(target_os = "macos")]
        {
            false
        }
    };
    if !matched {
        return None;
    }
    let (key, code) = named()?;
    Some(FrameKey::new(key, code, held, repeat))
}

/// Tells the window of `key`.
fn tell(app: &tauri::AppHandle, key: FrameKey) {
    if let Err(error) = app.emit(EVENT, key) {
        error!(%error, "telling the window of a key pressed in a preview");
    }
}

/// The `code` of the letter and digit keys, by their place on a US keyboard.
const LETTERS: [&str; 26] = [
    "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ", "KeyK", "KeyL",
    "KeyM", "KeyN", "KeyO", "KeyP", "KeyQ", "KeyR", "KeyS", "KeyT", "KeyU", "KeyV", "KeyW", "KeyX",
    "KeyY", "KeyZ",
];
const DIGITS: [&str; 10] = [
    "Digit0", "Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8",
    "Digit9",
];

/// The `code` of an XKB key code, as GDK reports it (the Linux input event
/// code plus 8): its letter or digit key's, else empty.
#[cfg_attr(
    not(any(target_os = "linux", test)),
    expect(dead_code, reason = "only GDK reports XKB key codes")
)]
fn xkb_code(keycode: u16) -> &'static str {
    // The rows of letters, as Linux numbers them from Q, A and Z.
    const ROWS: [(u16, &str); 3] = [(24, "qwertyuiop"), (38, "asdfghjkl"), (52, "zxcvbnm")];
    for (first, row) in ROWS {
        if let Some(letter) = keycode
            .checked_sub(first)
            .and_then(|index| row.as_bytes().get(usize::from(index)))
        {
            return LETTERS[usize::from(letter - b'a')];
        }
    }
    match keycode {
        // 1 to 9, then 0.
        10..=18 => DIGITS[usize::from(keycode - 9)],
        19 => DIGITS[0],
        _ => "",
    }
}

/// The `code` of an AppKit virtual key code (`kVK_ANSI_…`): its letter or
/// digit key's, else empty.
#[cfg_attr(
    not(any(target_os = "macos", test)),
    expect(dead_code, reason = "only macOS reports AppKit key codes")
)]
fn appkit_code(keycode: u16) -> &'static str {
    let letter = |c: u8| LETTERS[usize::from(c - b'a')];
    match keycode {
        0x00 => letter(b'a'),
        0x01 => letter(b's'),
        0x02 => letter(b'd'),
        0x03 => letter(b'f'),
        0x04 => letter(b'h'),
        0x05 => letter(b'g'),
        0x06 => letter(b'z'),
        0x07 => letter(b'x'),
        0x08 => letter(b'c'),
        0x09 => letter(b'v'),
        0x0b => letter(b'b'),
        0x0c => letter(b'q'),
        0x0d => letter(b'w'),
        0x0e => letter(b'e'),
        0x0f => letter(b'r'),
        0x10 => letter(b'y'),
        0x11 => letter(b't'),
        0x12 => DIGITS[1],
        0x13 => DIGITS[2],
        0x14 => DIGITS[3],
        0x15 => DIGITS[4],
        0x16 => DIGITS[6],
        0x17 => DIGITS[5],
        0x19 => DIGITS[9],
        0x1a => DIGITS[7],
        0x1c => DIGITS[8],
        0x1d => DIGITS[0],
        0x1f => letter(b'o'),
        0x20 => letter(b'u'),
        0x22 => letter(b'i'),
        0x23 => letter(b'p'),
        0x25 => letter(b'l'),
        0x26 => letter(b'j'),
        0x28 => letter(b'k'),
        0x2d => letter(b'n'),
        0x2e => letter(b'm'),
        _ => "",
    }
}

/// The `KeyboardEvent.key` WebKit gives a key from the characters AppKit
/// reports for it: those it types, or with Control held those it would type
/// without it (`charactersIgnoringModifiers`). A named key's private-use
/// function character or control character goes by its name, and a key
/// that types nothing, a dead key, is `Dead`. None for a function key the
/// window names no chord for.
#[cfg_attr(
    not(any(target_os = "macos", test)),
    expect(dead_code, reason = "only macOS reports AppKit characters")
)]
fn appkit_key(characters: &str) -> Option<String> {
    let mut chars = characters.chars();
    let Some(first) = chars.next() else {
        return Some("Dead".to_owned());
    };
    if chars.next().is_some() {
        return Some(characters.to_owned());
    }
    let name = match u32::from(first) {
        0x0d | 0x03 => "Enter",
        0x09 | 0x19 => "Tab",
        0x1b => "Escape",
        0x7f | 0x08 => "Backspace",
        0xf700 => "ArrowUp",
        0xf701 => "ArrowDown",
        0xf702 => "ArrowLeft",
        0xf703 => "ArrowRight",
        // F1 to F35.
        code @ 0xf704..=0xf726 => return Some(format!("F{}", code - 0xf704 + 1)),
        0xf728 => "Delete",
        0xf729 => "Home",
        0xf72b => "End",
        0xf72c => "PageUp",
        0xf72d => "PageDown",
        _ if first.is_control() || ('\u{f700}'..='\u{f8ff}').contains(&first) => return None,
        _ => return Some(first.to_string()),
    };
    Some(name.to_owned())
}

/// The `code` of a PC/AT Set 1 hardware scan code (as reported in WebView2's
/// `PhysicalKeyStatus.ScanCode`): its physical letter or digit key on a US
/// keyboard regardless of active layout (e.g. AZERTY/QWERTZ), else empty.
#[cfg_attr(
    not(any(target_os = "windows", test)),
    expect(dead_code, reason = "only Windows reports PC/AT scan codes")
)]
fn scancode_code(scan_code: u32, extended: bool) -> &'static str {
    if extended {
        return "";
    }
    const ROWS: [(u32, &str); 3] = [(0x10, "qwertyuiop"), (0x1E, "asdfghjkl"), (0x2C, "zxcvbnm")];
    for (first, row) in ROWS {
        if let Some(letter) = scan_code
            .checked_sub(first)
            .and_then(|index| row.as_bytes().get(index as usize))
        {
            return LETTERS[usize::from(letter - b'a')];
        }
    }
    match scan_code {
        // 1 to 9, then 0.
        0x02..=0x0A => DIGITS[(scan_code - 1) as usize],
        0x0B => DIGITS[0],
        _ => "",
    }
}

/// Named non-character keys and pure modifiers for a Win32 virtual key (`VK_*`).
/// Returns `Some(None)` for pure modifier keys (which never fire chords),
/// `Some(Some(name))` for named/navigation/function keys, and `None` for
/// layout-dependent printable keys that should go through `ToUnicodeEx`.
#[cfg_attr(
    not(any(target_os = "windows", test)),
    expect(dead_code, reason = "only Windows reports Win32 virtual-key codes")
)]
fn vk_named_key(vk: u32) -> Option<Option<String>> {
    let named = match vk {
        // Pure modifier keys never trigger chords on their own.
        0x10..=0x12 | 0x5B..=0x5C | 0xA0..=0xA5 => return Some(None),
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0D => "Enter",
        0x1B => "Escape",
        0x20 => " ",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "ArrowLeft",
        0x26 => "ArrowUp",
        0x27 => "ArrowRight",
        0x28 => "ArrowDown",
        0x2E => "Delete",
        0x70..=0x87 => return Some(Some(format!("F{}", vk - 0x70 + 1))),
        _ => return None,
    };
    Some(Some(named.to_owned()))
}

/// Fallback US-layout `KeyboardEvent.key` mapping for a Win32 virtual key
/// (`VK_*`) when `ToUnicodeEx` yields no character.
#[cfg_attr(
    not(any(target_os = "windows", test)),
    expect(dead_code, reason = "only Windows reports Win32 virtual-key codes")
)]
fn vk_key(vk: u32, shift: bool) -> Option<String> {
    if let Some(named) = vk_named_key(vk) {
        return named;
    }
    let named = match vk {
        0x41..=0x5A => {
            let base = if shift { b'A' } else { b'a' };
            return Some(char::from(base + (vk - 0x41) as u8).to_string());
        }
        0x30..=0x39 => {
            const SHIFTED_DIGITS: [char; 10] = [')', '!', '@', '#', '$', '%', '^', '&', '*', '('];
            let index = (vk - 0x30) as usize;
            let ch = if shift {
                SHIFTED_DIGITS[index]
            } else {
                char::from(b'0' + index as u8)
            };
            return Some(ch.to_string());
        }
        0x60..=0x69 => return Some(char::from(b'0' + (vk - 0x60) as u8).to_string()),
        0x6A => "*",
        0x6B => "+",
        0x6D => "-",
        0x6E => ".",
        0x6F => "/",
        0xBA => {
            if shift {
                ":"
            } else {
                ";"
            }
        }
        0xBB => {
            if shift {
                "+"
            } else {
                "="
            }
        }
        0xBC => {
            if shift {
                "<"
            } else {
                ","
            }
        }
        0xBD => {
            if shift {
                "_"
            } else {
                "-"
            }
        }
        0xBE => {
            if shift {
                ">"
            } else {
                "."
            }
        }
        0xBF => {
            if shift {
                "?"
            } else {
                "/"
            }
        }
        0xC0 => {
            if shift {
                "~"
            } else {
                "`"
            }
        }
        0xDB => {
            if shift {
                "{"
            } else {
                "["
            }
        }
        0xDC => {
            if shift {
                "|"
            } else {
                "\\"
            }
        }
        0xDD => {
            if shift {
                "}"
            } else {
                "]"
            }
        }
        0xDE => {
            if shift {
                "\""
            } else {
                "'"
            }
        }
        _ => return None,
    };
    Some(named.to_owned())
}

/// Resolves a Win32 virtual key + scan code to a layout-aware DOM
/// `KeyboardEvent.key` via `ToUnicodeEx` (using `wFlags = 0x4` so pending
/// dead-key state is never mutated), falling back to `vk_key` if `ToUnicodeEx`
/// returns no printable character.
#[cfg(target_os = "windows")]
fn windows_key_in_layout(
    vk: u32,
    scan_code: u32,
    shift: bool,
    caps_lock: bool,
    alt_gr: bool,
    layout: windows_sys::Win32::UI::Input::KeyboardAndMouse::HKL,
) -> Option<String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        ToUnicodeEx, VK_CAPITAL, VK_CONTROL, VK_MENU, VK_SHIFT,
    };

    if let Some(named) = vk_named_key(vk) {
        return named;
    }

    // Build a synthetic modifier state containing Shift, CapsLock, and AltGr
    // (never plain Ctrl, which would make `ToUnicodeEx` produce ASCII control
    // bytes instead of the layout's printable character).
    let mut state = [0u8; 256];
    if shift {
        state[usize::from(VK_SHIFT)] = 0x80;
    }
    if caps_lock {
        state[usize::from(VK_CAPITAL)] = 0x01;
    }
    if alt_gr {
        state[usize::from(VK_CONTROL)] = 0x80;
        state[usize::from(VK_MENU)] = 0x80;
    }

    // Bit 2 (`0x4`, Windows 10 1607+) tells `ToUnicodeEx` not to change
    // keyboard state, preserving any pending dead key.
    const DO_NOT_CHANGE_KEYBOARD_STATE: u32 = 0x4;
    let mut buf = [0u16; 8];
    // SAFETY: `state` is 256 bytes and `buf` holds `buf.len()` UTF-16 code units.
    let written = unsafe {
        ToUnicodeEx(
            vk,
            scan_code,
            state.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as i32,
            DO_NOT_CHANGE_KEYBOARD_STATE,
            layout,
        )
    };
    if written < 0 {
        return Some("Dead".to_owned());
    }
    if written > 0
        && let Ok(text) = String::from_utf16(&buf[..written as usize])
        && !text.is_empty()
        && !text.chars().all(char::is_control)
    {
        return Some(text);
    }
    vk_key(vk, shift)
}

/// Hears accelerator key presses in the main WebView2 window on Windows so
/// displaced menu shortcuts (`Ctrl+,`, `Ctrl+R`, `Ctrl+Shift+R`, `Ctrl+Shift+.`,
/// `Ctrl+O`, `Ctrl+P`, `Ctrl+S`, `Ctrl+W`, `Ctrl+Q`, plus custom remappings)
/// are consumed natively (`SetHandled(true)`) before WebView2's built-in
/// browser reload/print/save accelerators can fire, and `quote_selection` still
/// reaches focused sandboxed HTML preview iframes.
#[cfg(target_os = "windows")]
pub fn forward(window: &tauri::WebviewWindow) -> anyhow::Result<()> {
    forward_webview(window, false)
}

#[cfg(target_os = "windows")]
pub fn forward_browser(window: &tauri::WebviewWindow) -> anyhow::Result<()> {
    forward_webview(window, true)
}

#[cfg(target_os = "windows")]
fn forward_webview(window: &tauri::WebviewWindow, from_browser: bool) -> anyhow::Result<()> {
    use anyhow::Context;
    use tauri::Manager;
    use webview2_com::{
        AcceleratorKeyPressedEventHandler,
        Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_KEY_EVENT_KIND, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN,
            COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN, COREWEBVIEW2_PHYSICAL_KEY_STATUS,
        },
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, GetKeyboardLayout, VK_CAPITAL, VK_CONTROL, VK_LWIN, VK_MENU, VK_RMENU,
        VK_RWIN, VK_SHIFT,
    };

    let app = window.app_handle().clone();
    window
        .with_webview(move |webview| {
            let handler = AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                let mut vk = 0u32;
                let mut status = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
                // SAFETY: `args` is the live COM event argument passed by WebView2.
                unsafe {
                    args.KeyEventKind(&mut kind)?;
                    if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                        && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                    {
                        return Ok(());
                    }
                    args.VirtualKey(&mut vk)?;
                    args.PhysicalKeyStatus(&mut status)?;
                }
                let down = |key: u16| {
                    // SAFETY: `GetKeyState` queries the current thread's message-queue key state.
                    unsafe { GetKeyState(i32::from(key)) < 0 }
                };
                let toggled = |key: u16| {
                    // SAFETY: `GetKeyState` low bit reports toggle state (Caps Lock).
                    unsafe { (GetKeyState(i32::from(key)) & 1) != 0 }
                };
                let held = Modifiers {
                    command: down(VK_LWIN) || down(VK_RWIN),
                    control: down(VK_CONTROL),
                    shift: down(VK_SHIFT),
                    alt: down(VK_MENU),
                };
                let matches_menu_mods = !from_browser && held.in_any(&MENU_CHORDS.read(), false);
                let matches_quote_mods = held.in_any(&CHORDS.read(), false);
                if !matches_menu_mods && !matches_quote_mods {
                    return Ok(());
                }
                let code = scancode_code(status.ScanCode, status.IsExtendedKey.as_bool());
                let alt_gr = held.control && down(VK_RMENU);
                // SAFETY: `GetKeyboardLayout(0)` returns the current UI thread's active HKL.
                let layout = unsafe { GetKeyboardLayout(0) };
                let Some(key) = windows_key_in_layout(
                    vk,
                    status.ScanCode,
                    held.shift,
                    toggled(VK_CAPITAL),
                    alt_gr,
                    layout,
                ) else {
                    return Ok(());
                };
                let repeat = status.WasKeyDown.as_bool();
                if matches_menu_mods
                    && should_intercept_menu_chord(
                        is_listener_ready(),
                        &MENU_ACTION_CHORDS.read(),
                        held,
                        &key,
                        code,
                    )
                {
                    // Suppress WebView2's built-in browser accelerator (e.g. Ctrl+R
                    // reload or Ctrl+P print) and deliver the chord once via `EVENT`.
                    // SAFETY: `args` is the live COM event argument passed by WebView2.
                    unsafe {
                        args.SetHandled(true)?;
                    }
                    tell(&app, FrameKey::with_handled(key, code, held, repeat, true));
                    return Ok(());
                }
                if matches_quote_mods {
                    tell(
                        &app,
                        FrameKey::new(key, code, held, repeat).with_from_browser(from_browser),
                    );
                }
                Ok(())
            }));
            let mut token = 0i64;
            // SAFETY: `with_webview` runs on the main UI thread where `controller()` is live.
            if let Err(error) = unsafe {
                webview
                    .controller()
                    .add_AcceleratorKeyPressed(&handler, &mut token)
            } {
                error!(%error, "registering WebView2 AcceleratorKeyPressed hook");
            }
        })
        .context("Reaching the webview to hear keys pressed in a preview or browser tab")
}

/// Hears the key presses the page leaves unhandled in the main window's web
/// view. WebKitGTK's handler takes each key press and sends it to the page;
/// one the page leaves unhandled it gives back to GTK, which delivers it to
/// the web view again, where WebKit's handler passes it on. Connected after
/// that handler, this one hears only the second delivery, after the page.
#[cfg(target_os = "linux")]
pub fn forward(window: &tauri::WebviewWindow) -> anyhow::Result<()> {
    forward_webview(window, false)
}

#[cfg(target_os = "linux")]
pub fn forward_browser(window: &tauri::WebviewWindow) -> anyhow::Result<()> {
    forward_webview(window, true)
}

#[cfg(target_os = "linux")]
fn forward_webview(window: &tauri::WebviewWindow, from_browser: bool) -> anyhow::Result<()> {
    use anyhow::Context;
    use gtk::{gdk, glib, prelude::*};
    use tauri::Manager;

    let app = window.app_handle().clone();
    window
        .with_webview(move |webview| {
            webview
                .inner()
                .connect_local("key-press-event", true, move |values| {
                    if let Some(event) = values
                        .get(1)
                        .and_then(|value| value.get::<gdk::Event>().ok())
                        && let Some(press) = event.downcast_ref::<gdk::EventKey>()
                        && !press.is_modifier()
                    {
                        let state = press.state();
                        let held = Modifiers {
                            command: state.intersects(
                                gdk::ModifierType::META_MASK | gdk::ModifierType::SUPER_MASK,
                            ),
                            control: state.contains(gdk::ModifierType::CONTROL_MASK),
                            shift: state.contains(gdk::ModifierType::SHIFT_MASK),
                            alt: state.contains(gdk::ModifierType::MOD1_MASK),
                        };
                        // GDK does not mark a held key's repeats.
                        if let Some(key) = wanted(held, false, || {
                            Some((gdk_key(press.keyval())?, xkb_code(press.hardware_keycode())))
                        }) {
                            tell(&app, key.with_from_browser(from_browser));
                        }
                    }
                    Some(glib::Propagation::Proceed.into())
                });
        })
        .context("Reaching the webview to hear keys pressed in a preview or browser tab")
}

/// The `KeyboardEvent.key` WebKitGTK gives the key GDK names `keyval`: a
/// named key by its name, a dead key as `Dead`, else the character it
/// types; none for a key with no name the window knows.
#[cfg(target_os = "linux")]
fn gdk_key(keyval: gtk::gdk::keys::Key) -> Option<String> {
    use gtk::gdk::keys::constants as key;

    let name = match keyval {
        key::Return | key::KP_Enter | key::ISO_Enter => "Enter",
        key::Tab | key::KP_Tab | key::ISO_Left_Tab => "Tab",
        key::Escape => "Escape",
        key::BackSpace => "Backspace",
        key::Delete | key::KP_Delete => "Delete",
        key::KP_Space => " ",
        key::Up | key::KP_Up => "ArrowUp",
        key::Down | key::KP_Down => "ArrowDown",
        key::Left | key::KP_Left => "ArrowLeft",
        key::Right | key::KP_Right => "ArrowRight",
        key::Home | key::KP_Home => "Home",
        key::End | key::KP_End => "End",
        key::Page_Up | key::KP_Page_Up => "PageUp",
        key::Page_Down | key::KP_Page_Down => "PageDown",
        _ if (*key::F1..=*key::F35).contains(&*keyval) => {
            return Some(format!("F{}", *keyval - *key::F1 + 1));
        }
        _ if (*key::dead_grave..=*key::dead_greek).contains(&*keyval) => "Dead",
        // A character, the space included.
        _ => return Some(keyval.to_unicode().filter(|c| !c.is_control())?.to_string()),
    };
    Some(name.to_owned())
}

/// Hears the key presses the page leaves unhandled in the main window's web
/// view: WebKit sends each one it gave the page and the page left unhandled
/// through the app again, and the web view passes it up the responder
/// chain, to the view holding it (wry's `WryWebViewParent`, which hands it
/// to the menu bar). That view's `keyDown:` is replaced with one that tells
/// the window of the key, then does what it did. Call once, on the main
/// thread.
#[cfg(target_os = "macos")]
pub fn forward(window: &tauri::WebviewWindow) -> anyhow::Result<()> {
    use anyhow::Context;
    use objc2::{msg_send, runtime::AnyObject};
    use tauri::Manager;

    let ns_window = window.ns_window().context("Reaching the main NSWindow")?;
    // SAFETY: `ns_window` is the live main window, an NSWindow.
    let number: isize = unsafe { msg_send![&*ns_window.cast::<AnyObject>(), windowNumber] };
    let app = window.app_handle().clone();
    window
        .with_webview(move |webview| {
            if let Err(error) = appkit::install(app, number, webview.inner()) {
                error!(error = %format!("{error:#}"), "keys pressed in a preview go unheard");
            }
        })
        .context("Reaching the main webview to hear keys pressed in a preview")
}

#[cfg(target_os = "macos")]
pub fn forward_browser(window: &tauri::WebviewWindow) -> anyhow::Result<()> {
    use anyhow::Context;
    use objc2::{msg_send, runtime::AnyObject};

    let ns_window = window
        .ns_window()
        .context("Reaching the browser NSWindow")?;
    // SAFETY: `ns_window` is the live browser tab window, an NSWindow.
    let number: isize = unsafe { msg_send![&*ns_window.cast::<AnyObject>(), windowNumber] };
    appkit::register_browser_window(number);
    window.on_window_event(move |event| {
        if matches!(event, tauri::WindowEvent::Destroyed) {
            appkit::unregister_browser_window(number);
        }
    });
    Ok(())
}

#[cfg(target_os = "macos")]
mod appkit {
    use std::{
        collections::HashSet,
        ffi::c_void,
        panic::AssertUnwindSafe,
        sync::{LazyLock, OnceLock},
    };

    use anyhow::{Context, Result, bail};
    use objc2::{
        ffi, msg_send,
        runtime::{AnyClass, AnyObject, Imp, Sel},
        sel,
    };
    use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
    use parking_lot::RwLock;

    use super::{FrameKey, Modifiers, appkit_code, appkit_key, tell, wanted};

    type KeyDown = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);
    /// What hears a key the page left unhandled: the window, through `tell`.
    type Sink = Box<dyn Fn(FrameKey) + Send + Sync>;

    /// The number of the main window, whose keys are heard, and what hears them.
    static MAIN: OnceLock<(isize, Sink)> = OnceLock::new();
    /// Numbers of live built-in browser tab child windows whose unhandled keys
    /// are forwarded to the main window with `from_browser = true`.
    static BROWSER_WINDOWS: LazyLock<RwLock<HashSet<isize>>> =
        LazyLock::new(|| RwLock::new(HashSet::new()));
    /// `keyDown:` as the web view's holder had it before `hook`.
    static ORIGINAL: OnceLock<KeyDown> = OnceLock::new();

    pub fn register_browser_window(number: isize) {
        BROWSER_WINDOWS.write().insert(number);
    }

    pub fn unregister_browser_window(number: isize) {
        BROWSER_WINDOWS.write().remove(&number);
    }

    /// Replaces `keyDown:` on the class of the view holding `web_view`, the
    /// main window's WKWebView, numbered `number`, so the window hears the
    /// keys the page leaves unhandled.
    pub fn install(app: tauri::AppHandle, number: isize, web_view: *mut c_void) -> Result<()> {
        hook(
            wry_holder,
            number,
            web_view,
            Box::new(move |key| tell(&app, key)),
        )
    }

    /// Whether `class` is the view wry puts the web view in: a direct NSView
    /// subclass named for wry's `WryWebViewParent`. objc2 names it after the
    /// struct, its module and wry's version
    /// (`wry::wkwebview::class::wry_web_view_parent::WryWebViewParent0.57.0`),
    /// so only the struct's name is matched. Never NSView itself.
    fn wry_holder(class: &AnyClass) -> bool {
        const NAME: &[u8] = b"WryWebViewParent";
        let named = class
            .name()
            .to_bytes()
            .windows(NAME.len())
            .any(|part| part == NAME);
        named
            && AnyClass::get(c"NSView").is_some_and(|view| {
                class
                    .superclass()
                    .is_some_and(|parent| std::ptr::eq(parent, view))
            })
    }

    /// Replaces `keyDown:` on the class of the object holding `web_view` (its
    /// `superview`), when `is_holder` takes that class: only wry's own, never
    /// NSView or a class River Pilot does not know. Whatever else it finds, or does
    /// not find, it says before it changes anything, and leaves the class as
    /// it was. `web_view` is a live object that answers `superview`.
    fn hook(
        is_holder: fn(&AnyClass) -> bool,
        number: isize,
        web_view: *mut c_void,
        sink: Sink,
    ) -> Result<()> {
        // SAFETY: `web_view` is live and answers `superview`, as an NSView does.
        let view: &AnyObject = unsafe { &*web_view.cast::<AnyObject>() };
        // SAFETY: `superview` returns the object holding it, or nil.
        let parent: *mut AnyObject = unsafe { msg_send![view, superview] };
        anyhow::ensure!(!parent.is_null(), "The web view is in no view");
        // SAFETY: `parent` is a live object, so its class is live.
        let class: &AnyClass = unsafe { &*ffi::object_getClass(parent.cast_const()) };
        if !is_holder(class) {
            bail!("The web view is in a {:?}, not wry's view", class.name());
        }
        let selector = sel!(keyDown:);
        let method = class
            .instance_method(selector)
            .context("The web view's holder has no keyDown:")?;
        // SAFETY: `keyDown:` takes the view, its selector, and the event, and
        // returns nothing.
        let original = unsafe { std::mem::transmute::<Imp, KeyDown>(method.implementation()) };
        if ORIGINAL.set(original).is_err() || MAIN.set((number, sink)).is_err() {
            bail!("The key hook is already installed");
        }
        // SAFETY: replacing the method on the holder's own class, never NSView,
        // leaves every other class untouched. The replacement has the same
        // signature and calls `original` with every event it is sent.
        unsafe {
            ffi::class_replaceMethod(
                std::ptr::from_ref(class).cast_mut(),
                selector,
                std::mem::transmute::<KeyDown, Imp>(key_down),
                c"v@:@".as_ptr(),
            );
        }
        Ok(())
    }

    /// Hands every event to the view's own `keyDown:`, as before `install`,
    /// after telling the window of it when it is a key the page left
    /// unhandled. River Pilot's part can never keep an event from the original or
    /// unwind into AppKit: a panic in it is caught here and the event goes
    /// on. `ORIGINAL` is set before `install` puts this in place.
    unsafe extern "C-unwind" fn key_down(this: *mut AnyObject, cmd: Sel, event: *mut AnyObject) {
        let heard = std::panic::catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: AppKit sends `keyDown:` a live event, or nil, on the
            // main thread, alive for this call.
            if let Some(press) = unsafe { event.cast::<NSEvent>().as_ref() } {
                hear(press);
            }
        }));
        if let Err(payload) = heard {
            // The panic hook has reported it already. Dropping the payload
            // runs its destructor, which can panic in turn, outside this
            // guard: it is kept instead.
            std::mem::forget(payload);
        }
        if let Some(original) = ORIGINAL.get() {
            // SAFETY: `original` is the class's previous implementation of
            // this very selector, called with the arguments it received.
            unsafe { original(this, cmd, event) };
        }
    }

    /// Tells the window of `press` when it is a key down in the main window or a
    /// registered built-in browser tab window that could be a bound chord.
    fn hear(press: &NSEvent) {
        let Some((main, sink)) = MAIN.get() else {
            return;
        };
        // AppKit raises for `characters`, `keyCode` or `isARepeat` asked of
        // any other event.
        if press.r#type() != NSEventType::KeyDown {
            return;
        }
        let number = press.windowNumber();
        let from_browser = if number == *main {
            false
        } else if BROWSER_WINDOWS.read().contains(&number) {
            true
        } else {
            return;
        };
        let flags = press.modifierFlags();
        let held = Modifiers {
            command: flags.contains(NSEventModifierFlags::Command),
            control: flags.contains(NSEventModifierFlags::Control),
            shift: flags.contains(NSEventModifierFlags::Shift),
            alt: flags.contains(NSEventModifierFlags::Option),
        };
        let typed = || {
            let characters = if held.control {
                press.charactersIgnoringModifiers()
            } else {
                press.characters()
            };
            let key = appkit_key(&characters.map(|text| text.to_string()).unwrap_or_default())?;
            Some((key, appkit_code(press.keyCode())))
        };
        if let Some(key) = wanted(held, press.isARepeat(), typed) {
            sink(key.with_from_browser(from_browser));
        }
    }

    #[cfg(test)]
    mod tests {
        use std::{
            ptr,
            sync::{
                Mutex,
                atomic::{AtomicPtr, AtomicUsize, Ordering},
            },
        };

        use objc2::{
            AnyThread, ClassType, define_class,
            rc::Retained,
            runtime::{ClassBuilder, NSObject},
        };
        use objc2_foundation::{NSPoint, NSString};

        use std::ffi::CStr;

        use super::*;

        /// Events the stand-in holder's own `keyDown:` was sent.
        static HANDED_ON: AtomicUsize = AtomicUsize::new(0);
        /// The stand-in holder, which the stand-in web view names its superview.
        static HOLDER_OBJECT: AtomicPtr<AnyObject> = AtomicPtr::new(ptr::null_mut());
        /// The keys the window was told of.
        static TOLD: Mutex<Vec<FrameKey>> = Mutex::new(Vec::new());

        define_class!(
            // SAFETY: NSObject has no subclassing requirements, and this
            // does not implement Drop.
            #[unsafe(super(NSObject))]
            #[name = "RiverPilotTestKeyHolder"]
            struct Holder;

            impl Holder {
                #[unsafe(method(keyDown:))]
                fn key_down(&self, _event: *mut AnyObject) {
                    HANDED_ON.fetch_add(1, Ordering::SeqCst);
                }
            }
        );

        define_class!(
            // SAFETY: as `Holder`.
            #[unsafe(super(NSObject))]
            #[name = "RiverPilotTestWebView"]
            struct WebView;

            impl WebView {
                #[unsafe(method(superview))]
                fn superview(&self) -> *mut AnyObject {
                    HOLDER_OBJECT.load(Ordering::SeqCst)
                }
            }
        );

        impl Holder {
            fn create() -> Retained<Self> {
                let this = Self::alloc().set_ivars(());
                // SAFETY: NSObject's `init`.
                unsafe { msg_send![super(this), init] }
            }
        }

        impl WebView {
            fn create() -> Retained<Self> {
                let this = Self::alloc().set_ivars(());
                // SAFETY: NSObject's `init`.
                unsafe { msg_send![super(this), init] }
            }
        }

        fn key(
            flags: NSEventModifierFlags,
            characters: &str,
            code: u16,
            window: isize,
        ) -> Retained<NSEvent> {
            let characters = NSString::from_str(characters);
            NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                NSEventType::KeyDown,
                NSPoint::new(0.0, 0.0),
                flags,
                0.0,
                window,
                None,
                &characters,
                &characters,
                false,
                code,
            )
            .expect("AppKit makes a key event")
        }

        fn told() -> Vec<String> {
            TOLD.lock()
                .expect("the told keys")
                .iter()
                .map(|key| key.key.clone())
                .collect()
        }

        /// The hook on a stand-in for wry's view, sent events as AppKit sends
        /// `keyDown:`: it hands every one on, whatever River Pilot makes of it.
        #[test]
        fn the_hook_hands_every_event_on_and_tells_only_of_a_bound_chord() {
            let _chords = crate::frame_keys::tests::CHORDS_HELD.lock();
            let mut bindings = std::collections::BTreeMap::new();
            bindings.insert("quote_selection".to_owned(), vec!["cmd+e".to_owned()]);
            bindings.insert(
                "focus_left_pane".to_owned(),
                vec!["cmd+alt+arrowleft".to_owned()],
            );
            bindings.insert(
                "focus_right_pane".to_owned(),
                vec!["cmd+alt+arrowright".to_owned()],
            );
            super::super::bind(&bindings);
            let holder = Holder::create();
            HOLDER_OBJECT.store(
                Retained::as_ptr(&holder).cast_mut().cast(),
                Ordering::SeqCst,
            );
            let web_view = WebView::create();
            let web_view_ptr: *mut c_void = Retained::as_ptr(&web_view).cast_mut().cast();
            let sink = || -> Sink {
                Box::new(|key: FrameKey| {
                    assert_ne!(key.key, "p", "a panic in River Pilot's part");
                    TOLD.lock().expect("the told keys").push(key);
                })
            };

            // A holder of a class it does not know is left as it was.
            assert!(hook(wry_holder, 7, web_view_ptr, sink()).is_err());
            assert!(ORIGINAL.get().is_none() && MAIN.get().is_none());
            let send = |event: &NSEvent| {
                // SAFETY: `keyDown:` takes an event and returns nothing.
                let () = unsafe { msg_send![&*holder, keyDown: event] };
            };
            send(&key(NSEventModifierFlags::Command, "e", 0x0e, 7));
            assert_eq!(HANDED_ON.load(Ordering::SeqCst), 1);
            assert!(told().is_empty());

            let stand_in = |class: &AnyClass| class.name() == c"RiverPilotTestKeyHolder";
            hook(stand_in, 7, web_view_ptr, sink()).expect("the hook goes in");
            assert!(hook(stand_in, 7, web_view_ptr, sink()).is_err(), "once");
            // ⌘E in the main window: the window hears it, and so does the holder.
            send(&key(NSEventModifierFlags::Command, "e", 0x0e, 7));
            assert_eq!(told(), ["e"]);
            assert_eq!(TOLD.lock().expect("the told keys")[0].code, "KeyE");
            assert_eq!(HANDED_ON.load(Ordering::SeqCst), 2);
            // A key typed, and ⌘E in another window, go on as they came.
            send(&key(NSEventModifierFlags::empty(), "x", 0x07, 7));
            send(&key(NSEventModifierFlags::Command, "e", 0x0e, 8));
            // Not a key: AppKit raises for its characters, which are never asked.
            let click = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                NSEventType::LeftMouseDown,
                NSPoint::new(0.0, 0.0),
                NSEventModifierFlags::Command,
                0.0,
                7,
                None,
                0,
                1,
                1.0,
            )
            .expect("AppKit makes a mouse event");
            send(&click);
            // A panic in River Pilot's part stays there.
            send(&key(NSEventModifierFlags::Command, "p", 0x23, 7));
            assert_eq!(told(), ["e"]);
            assert_eq!(HANDED_ON.load(Ordering::SeqCst), 6, "every event went on");

            // A registered browser tab window forwards tab shortcuts with `from_browser = true`,
            // and stops forwarding once unregistered.
            register_browser_window(42);
            send(&key(
                NSEventModifierFlags::Command | NSEventModifierFlags::Option,
                "\u{f703}",
                0x7c,
                42,
            ));
            {
                let events = TOLD.lock().expect("the told keys");
                assert_eq!(events.len(), 2);
                assert_eq!(events[1].key, "ArrowRight");
                assert!(events[1].meta_key && events[1].alt_key);
                assert!(events[1].from_browser);
                assert!(!events[0].from_browser);
            }
            unregister_browser_window(42);
            send(&key(
                NSEventModifierFlags::Command | NSEventModifierFlags::Option,
                "\u{f702}",
                0x7b,
                42,
            ));
            assert_eq!(told(), ["e", "ArrowRight"]);
        }

        /// wry's view by the name objc2 gives it, whatever wry's version, and
        /// nothing else.
        #[test]
        fn only_wrys_view_takes_the_hook() {
            let view = AnyClass::get(c"NSView").expect("AppKit's NSView");
            let class = |name: &CStr, superclass: &AnyClass| {
                ClassBuilder::new(name, superclass)
                    .expect("a class of that name is new")
                    .register()
            };
            // As objc2 names wry's, from a version no build of wry has.
            let wry = class(
                c"wry::wkwebview::class::wry_web_view_parent::WryWebViewParent0.0.0-test",
                view,
            );
            assert!(wry_holder(wry));
            assert!(wry_holder(class(c"WryWebViewParentTest", view)));
            assert!(!wry_holder(view), "never NSView itself");
            assert!(!wry_holder(class(c"RiverPilotTestOtherView", view)));
            assert!(!wry_holder(class(
                c"RiverPilotTestWryWebViewParent",
                NSObject::class()
            )));
            assert!(!wry_holder(class(
                c"RiverPilotTestDeeperWryWebViewParent",
                wry
            )));
            assert!(!wry_holder(Holder::class()));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Held by a test that binds chords, which every test shares.
    pub(crate) static CHORDS_HELD: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn held(command: bool, control: bool, shift: bool, alt: bool) -> Modifiers {
        Modifiers {
            command,
            control,
            shift,
            alt,
        }
    }

    #[test]
    fn a_chord_names_its_modifiers_as_the_window_spells_them() {
        assert_eq!(
            Modifiers::of_chord("cmd+e"),
            Modifiers {
                command: true,
                ..Modifiers::default()
            }
        );
        assert_eq!(
            Modifiers::of_chord("Mod+Shift+?"),
            Modifiers {
                command: true,
                shift: true,
                ..Modifiers::default()
            }
        );
        assert_eq!(
            Modifiers::of_chord("ctrl+option+++"),
            Modifiers {
                control: true,
                alt: true,
                ..Modifiers::default()
            }
        );
        assert_eq!(Modifiers::of_chord("q"), Modifiers::default());
        assert_eq!(Modifiers::of_chord("+"), Modifiers::default());
    }

    #[test]
    fn only_a_key_with_a_bound_chords_modifiers_reaches_the_window() {
        let chords = [Modifiers::of_chord("cmd+e")];
        // On a Mac, Command is not Control.
        assert!(held(true, false, false, false).in_any(&chords, true));
        assert!(!held(false, true, false, false).in_any(&chords, true));
        assert!(!held(true, false, true, false).in_any(&chords, true));
        assert!(!held(false, false, false, false).in_any(&chords, true));
        // Elsewhere Command is Control, and either key holds it.
        assert!(held(false, true, false, false).in_any(&chords, false));
        assert!(held(true, false, false, false).in_any(&chords, false));
        assert!(!held(false, true, false, true).in_any(&chords, false));
        // A chord without modifiers, and none bound.
        assert!(held(false, false, false, false).in_any(&[Modifiers::of_chord("q")], true));
        assert!(!held(true, false, false, false).in_any(&[], true));
    }

    #[test]
    fn the_bindings_in_force_replace_the_defaults() {
        let _chords = CHORDS_HELD.lock();
        assert_eq!(
            action_chords(None),
            [
                Modifiers {
                    command: true,
                    ..Modifiers::default()
                },
                Modifiers {
                    command: true,
                    alt: true,
                    ..Modifiers::default()
                },
            ],
            "the defaults: cmd+e/cmd+f and cmd+alt+arrowleft/right"
        );
        let mut bindings = std::collections::BTreeMap::new();
        bindings.insert(
            "quote_selection".to_owned(),
            vec!["alt+shift+q".to_owned(), String::new()],
        );
        bindings.insert("find_in_chat".to_owned(), vec!["ctrl+f".to_owned()]);
        bindings.insert("previous_tab".to_owned(), vec!["cmd+shift+[".to_owned()]);
        bindings.insert("next_tab".to_owned(), vec!["cmd+shift+]".to_owned()]);
        bindings.insert("save".to_owned(), vec!["cmd+s".to_owned()]);
        bind(&bindings);
        assert_eq!(
            *CHORDS.read(),
            [
                Modifiers {
                    shift: true,
                    alt: true,
                    ..Modifiers::default()
                },
                Modifiers {
                    control: true,
                    ..Modifiers::default()
                },
                Modifiers {
                    command: true,
                    shift: true,
                    ..Modifiers::default()
                },
            ]
        );
        bindings.insert("quote_selection".to_owned(), Vec::new());
        bindings.insert("find_in_chat".to_owned(), Vec::new());
        bindings.insert("previous_tab".to_owned(), Vec::new());
        bindings.insert("next_tab".to_owned(), Vec::new());
        bind(&bindings);
        assert!(CHORDS.read().is_empty(), "unbound actions take no keys");
        *CHORDS.write() = action_chords(None);
    }

    #[test]
    fn custom_header_menu_chords_include_menu_actions_and_respect_remapping() {
        let defaults = menu_chords(None);
        // Ctrl (Settings, Refresh, Close Tab, Quit) and Ctrl+Shift (Refresh All, Stop All).
        assert!(held(false, true, false, false).in_any(&defaults, false));
        assert!(held(false, true, true, false).in_any(&defaults, false));
        assert!(!held(false, false, false, true).in_any(&defaults, false));

        let mut custom = std::collections::BTreeMap::new();
        custom.insert("settings".to_owned(), vec!["alt+,".to_owned()]);
        let updated = menu_chords(Some(&custom));
        assert!(held(false, false, false, true).in_any(&updated, false));
    }

    #[test]
    fn win32_scancodes_and_menu_chords_preserve_physical_and_shifted_semantics() {
        // PC/AT Set 1 scan codes map physical key positions regardless of layout (e.g. AZERTY).
        assert_eq!(scancode_code(0x10, false), "KeyQ");
        assert_eq!(scancode_code(0x12, false), "KeyE");
        assert_eq!(scancode_code(0x1E, false), "KeyA");
        assert_eq!(scancode_code(0x32, false), "KeyM");
        assert_eq!(scancode_code(0x02, false), "Digit1");
        assert_eq!(scancode_code(0x0B, false), "Digit0");
        assert_eq!(
            scancode_code(0x10, true),
            "",
            "extended keys have no letter code"
        );
        assert_eq!(
            scancode_code(0x33, false),
            "",
            "comma has no letter/digit code"
        );

        let mut letters: Vec<_> = (0x01..=0x39)
            .map(|scan| scancode_code(scan, false))
            .filter(|code| code.starts_with("Key"))
            .collect();
        letters.sort_unstable();
        assert_eq!(letters, LETTERS, "every physical letter once");

        assert_eq!(vk_key(0x51, false).as_deref(), Some("q"));
        assert_eq!(vk_key(0x51, true).as_deref(), Some("Q"));
        assert_eq!(vk_key(0xBC, false).as_deref(), Some(","));
        assert_eq!(vk_key(0xBE, false).as_deref(), Some("."));
        assert_eq!(vk_key(0xBE, true).as_deref(), Some(">"));
        assert_eq!(vk_key(0x1B, false).as_deref(), Some("Escape"));
        assert_eq!(vk_key(0x74, false).as_deref(), Some("F5"));
        assert_eq!(vk_key(0x11, false), None, "pure Control modifier");
        assert_eq!(vk_key(0x10, true), None, "pure Shift modifier");

        // Exact menu-chord matching intercepts Ctrl+R, Ctrl+Shift+R, Ctrl+,, Ctrl+Shift+.,
        // Ctrl+Q, Ctrl+P, Ctrl+S, Ctrl+O, Ctrl+W, and leaves editing/non-menu shortcuts alone.
        let defaults = menu_action_chords(None);
        assert!(matches_menu_chord(
            &defaults,
            held(false, true, false, false),
            "r",
            "KeyR"
        ));
        assert!(matches_menu_chord(
            &defaults,
            held(false, true, true, false),
            "R",
            "KeyR"
        ));
        assert!(matches_menu_chord(
            &defaults,
            held(false, true, false, false),
            ",",
            ""
        ));
        assert!(matches_menu_chord(
            &defaults,
            held(false, true, true, false),
            ">",
            ""
        ));
        assert!(matches_menu_chord(
            &defaults,
            held(false, true, true, false),
            ".",
            ""
        ));
        assert!(matches_menu_chord(
            &defaults,
            held(false, true, false, false),
            "q",
            "KeyQ"
        ));
        assert!(matches_menu_chord(
            &defaults,
            held(false, true, false, false),
            "p",
            "KeyP"
        ));
        assert!(matches_menu_chord(
            &defaults,
            held(false, true, false, false),
            "s",
            "KeyS"
        ));
        assert!(!matches_menu_chord(
            &defaults,
            held(false, true, false, false),
            "c",
            "KeyC"
        ));
        assert!(!matches_menu_chord(
            &defaults,
            held(false, true, false, false),
            "v",
            "KeyV"
        ));
        assert!(!matches_menu_chord(
            &defaults,
            held(false, true, false, false),
            "e",
            "KeyE"
        ));
        assert!(!matches_menu_chord(
            &defaults,
            held(false, false, false, false),
            "r",
            "KeyR"
        ));

        // Alt remappings match via physical scan-code `Key*` even when Alt modifies `key`.
        let mut custom = std::collections::BTreeMap::new();
        custom.insert("settings".to_owned(), vec!["alt+q".to_owned()]);
        let updated = menu_action_chords(Some(&custom));
        assert!(matches_menu_chord(
            &updated,
            held(false, false, false, true),
            "œ",
            "KeyQ"
        ));

        // Before `attachFrameKeys` signals readiness (startup / startup failure / reload),
        // native interception stays off so `bootstrap.ts`'s DOM `Ctrl+Q` handler receives the key.
        assert!(!should_intercept_menu_chord(
            false,
            &defaults,
            held(false, true, false, false),
            "q",
            "KeyQ"
        ));
        assert!(should_intercept_menu_chord(
            true,
            &defaults,
            held(false, true, false, false),
            "q",
            "KeyQ"
        ));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_to_unicode_ex_respects_keyboard_layout_and_shift() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            GetKeyboardLayoutList, LoadKeyboardLayoutW, UnloadKeyboardLayout,
        };

        let mut existing = [std::ptr::null_mut(); 32];
        // SAFETY: `existing` holds 32 HKL slots.
        let count = unsafe { GetKeyboardLayoutList(existing.len() as i32, existing.as_mut_ptr()) };
        let existing = &existing[..count.max(0) as usize];

        let load = |klid: &str| {
            let wide: Vec<u16> = klid.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: null-terminated UTF-16 KLID string; KLF_NOTELLSHELL (0x80) avoids shell flicker.
            unsafe { LoadKeyboardLayoutW(wide.as_ptr(), 0x80) }
        };

        // US English (00000409): VK_OEM_PERIOD (0xBE) unshifted -> '.', shifted -> '>'.
        let us = load("00000409");
        assert!(!us.is_null());
        assert_eq!(
            windows_key_in_layout(0xBE, 0x34, false, false, false, us).as_deref(),
            Some(".")
        );
        assert_eq!(
            windows_key_in_layout(0xBE, 0x34, true, false, false, us).as_deref(),
            Some(">")
        );
        if !existing.contains(&us) {
            // SAFETY: unloading a layout this test loaded.
            unsafe {
                UnloadKeyboardLayout(us);
            }
        }

        // German (00000407): VK_OEM_4 (0xDB, scan 0x0C) unshifted -> 'ß', shifted -> '?'.
        let de = load("00000407");
        assert!(!de.is_null());
        assert_eq!(
            windows_key_in_layout(0xDB, 0x0C, false, false, false, de).as_deref(),
            Some("ß")
        );
        assert_eq!(
            windows_key_in_layout(0xDB, 0x0C, true, false, false, de).as_deref(),
            Some("?")
        );
        // German dead key '^' (VK_OEM_5 0xDC, scan 0x29) reports "Dead" without mutating state.
        assert_eq!(
            windows_key_in_layout(0xDC, 0x29, false, false, false, de).as_deref(),
            Some("Dead")
        );
        // Subsequent translation still produces plain 'a' (proving dead-key state was preserved).
        assert_eq!(
            windows_key_in_layout(0x41, 0x1E, false, false, false, de).as_deref(),
            Some("a")
        );
        if !existing.contains(&de) {
            // SAFETY: unloading a layout this test loaded.
            unsafe {
                UnloadKeyboardLayout(de);
            }
        }
    }

    #[test]
    fn appkit_characters_become_the_windows_key_names() {
        assert_eq!(appkit_key("e").as_deref(), Some("e"));
        assert_eq!(appkit_key("E").as_deref(), Some("E"));
        assert_eq!(appkit_key("?").as_deref(), Some("?"));
        assert_eq!(appkit_key("\r").as_deref(), Some("Enter"));
        assert_eq!(appkit_key("\u{1b}").as_deref(), Some("Escape"));
        assert_eq!(appkit_key(" ").as_deref(), Some(" "));
        assert_eq!(appkit_key("\u{f700}").as_deref(), Some("ArrowUp"));
        assert_eq!(appkit_key("\u{f708}").as_deref(), Some("F5"));
        assert_eq!(appkit_key("\u{f72d}").as_deref(), Some("PageDown"));
        assert_eq!(
            appkit_key("").as_deref(),
            Some("Dead"),
            "a dead key types nothing"
        );
        assert_eq!(
            appkit_key("\u{f739}"),
            None,
            "a function key the window names no chord for"
        );
    }

    #[test]
    fn letter_and_digit_keys_go_by_their_place_on_the_keyboard() {
        // XKB key codes: the Linux input event code plus 8.
        assert_eq!(xkb_code(24), "KeyQ");
        assert_eq!(xkb_code(26), "KeyE");
        assert_eq!(xkb_code(33), "KeyP");
        assert_eq!(xkb_code(38), "KeyA");
        assert_eq!(xkb_code(46), "KeyL");
        assert_eq!(xkb_code(52), "KeyZ");
        assert_eq!(xkb_code(58), "KeyM");
        assert_eq!(xkb_code(10), "Digit1");
        assert_eq!(xkb_code(18), "Digit9");
        assert_eq!(xkb_code(19), "Digit0");
        for other in [0, 9, 20, 34, 47, 59, 65, 255] {
            assert_eq!(xkb_code(other), "", "{other}");
        }
        // AppKit's `kVK_ANSI_…` codes.
        assert_eq!(appkit_code(0x00), "KeyA");
        assert_eq!(appkit_code(0x0e), "KeyE");
        assert_eq!(appkit_code(0x0c), "KeyQ");
        assert_eq!(appkit_code(0x2e), "KeyM");
        assert_eq!(appkit_code(0x12), "Digit1");
        assert_eq!(appkit_code(0x1d), "Digit0");
        assert_eq!(appkit_code(0x31), "", "Space");
        let mut letters: Vec<_> = (0..=0x2e)
            .map(appkit_code)
            .filter(|code| code.starts_with("Key"))
            .collect();
        letters.sort_unstable();
        assert_eq!(letters, LETTERS, "every letter, once");
    }

    #[test]
    fn a_key_goes_to_the_window_as_keyboard_event_fields() {
        assert_eq!(
            serde_json::to_value(FrameKey::new(
                "e".to_owned(),
                "KeyE",
                held(true, false, false, false),
                false
            ))
            .expect("serializes"),
            serde_json::json!({
                "key": "e",
                "code": "KeyE",
                "metaKey": true,
                "ctrlKey": false,
                "shiftKey": false,
                "altKey": false,
                "repeat": false,
            })
        );
    }
}
