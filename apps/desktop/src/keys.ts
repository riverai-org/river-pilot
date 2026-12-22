import { createContext } from 'react';
import keybindings from './keybindings.json';
import { defaultConfig, type Config, type KeyAction } from './types';

/** The config whose shortcut table components below the app read. */
export const KeyConfig = createContext<Config>(defaultConfig);

export type KeyScope = 'app' | 'menu' | 'message' | 'plan' | 'daily';

/** A command's entry in `keybindings.json`. */
interface Registered {
  scope: string;
  label: string;
  keys: string[];
  yields?: boolean;
  numbered?: boolean;
}

const REGISTRY: Record<KeyAction, Registered> = keybindings satisfies Record<string, Registered>;

/** Every shortcut action, its scope, Settings label, and default chords. */
export const KEY_ACTIONS = Object.entries(REGISTRY) as [
  KeyAction,
  Registered & { scope: KeyScope },
][];

export interface Chord {
  /** The Command key; `mod`, as hosts before `ctrl` meant Control spell it, means the same. */
  cmd: boolean;
  ctrl: boolean;
  shift: boolean;
  alt: boolean;
  key: string;
}

export function parseChord(text: string): Chord {
  const parts = text.toLowerCase().split('+');
  const key = text.endsWith('++') || text === '+' ? '+' : (parts.pop() ?? '');
  const has = (...names: string[]) => parts.some((part) => names.includes(part));
  return {
    cmd: has('mod', 'cmd', 'command'),
    ctrl: has('ctrl', 'control'),
    shift: has('shift'),
    alt: has('alt', 'option', 'opt'),
    key: key === ' ' ? 'space' : key,
  };
}

/**
 * Whether Command and Control are separate modifiers here. On macOS they are;
 * elsewhere there is no Command key, and `cmd` and `ctrl` both mean Control.
 */
function separateControl(): boolean {
  return isMac();
}

/** Whether this window runs on a Mac. */
export function isMac(): boolean {
  return (globalThis.navigator?.platform ?? '').toLowerCase().includes('mac');
}

/** Whether this window runs on Linux. */
export function isLinux(): boolean {
  return (globalThis.navigator?.platform ?? '').toLowerCase().includes('linux');
}

/** Whether this window runs on Windows. */
export function isWindows(): boolean {
  return (globalThis.navigator?.platform ?? '').toLowerCase().includes('win');
}

/**
 * Whether this window draws its own frameless header (menu bar and window controls)
 * instead of relying on a native OS title bar and menu bar (Linux and Windows).
 */
export function hasCustomHeader(): boolean {
  if (typeof document !== 'undefined' && 'customHeader' in document.documentElement.dataset) {
    return true;
  }
  return (
    (isLinux() || isWindows()) &&
    typeof window !== 'undefined' &&
    '__TAURI_INTERNALS__' in (window as unknown as Record<string, unknown>)
  );
}

/**
 * Whether a link click holds the platform's external-browser modifier:
 * `⌘-click` on macOS, `Ctrl+click` on Linux and Windows. On macOS, Control-click
 * opens the context menu and is never treated as an external-browser click;
 * `Alt` is reserved for quick-copy.
 */
export function isExternalBrowserClick(
  event: Pick<MouseEvent, 'metaKey' | 'ctrlKey' | 'altKey'>,
): boolean {
  if (event.altKey) return false;
  return isMac() ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
}

/** Short label for the platform's external-browser modifier click (`⌘-click` / `Ctrl+click`). */
export function externalBrowserClickLabel(): string {
  return isMac() ? '⌘-click' : 'Ctrl+click';
}

function eventKey(event: KeyboardEvent): string {
  if (event.altKey) {
    if (/^Key[A-Z]$/.test(event.code)) return event.code.slice(3).toLowerCase();
    if (/^Digit[0-9]$/.test(event.code)) return event.code.slice(5);
  }
  return event.key === ' ' ? 'space' : event.key.toLowerCase();
}

/**
 * What each US punctuation and digit key types with Shift. macOS reports a
 * Command-Shift chord's key as the unshifted character (`⌘⇧/` arrives as
 * `/`) and other platforms as the shifted one (`?`), so a shifted chord
 * matches either character of the key it names. The reported character
 * decides, not the physical key: on a German layout ⌘⇧ß types `?` and
 * reaches `cmd+shift+/`, while the key at the US slash position types `_`
 * and does not.
 */
const SHIFTED: Record<string, string> = {
  '`': '~',
  '1': '!',
  '2': '@',
  '3': '#',
  '4': '$',
  '5': '%',
  '6': '^',
  '7': '&',
  '8': '*',
  '9': '(',
  '0': ')',
  '-': '_',
  '=': '+',
  '[': '{',
  ']': '}',
  '\\': '|',
  ';': ':',
  "'": '"',
  ',': '<',
  '.': '>',
  '/': '?',
};

const UNSHIFTED = Object.fromEntries(
  Object.entries(SHIFTED).map(([key, shifted]) => [shifted, key]),
);

function shiftedCounterpart(key: string): string | undefined {
  return Object.hasOwn(SHIFTED, key)
    ? SHIFTED[key]
    : Object.hasOwn(UNSHIFTED, key)
      ? UNSHIFTED[key]
      : undefined;
}

/** The keys `event` stands for: the reported character and, when Shift is held, the key's other character. */
function eventKeys(event: KeyboardEvent): string[] {
  const key = eventKey(event);
  const other = event.shiftKey ? shiftedCounterpart(key) : undefined;
  return other ? [key, other] : [key];
}

/**
 * Whether `event` holds exactly `chord`'s Command and Control. A Control key
 * with nothing bound to it is left to the system, as in any Mac app.
 */
function commandMatches(chord: Chord, event: KeyboardEvent): boolean {
  if (separateControl()) return chord.cmd === event.metaKey && chord.ctrl === event.ctrlKey;
  return (chord.cmd || chord.ctrl) === (event.metaKey || event.ctrlKey);
}

export function matches(chord: Chord, event: KeyboardEvent): number | null {
  if (!commandMatches(chord, event) || chord.shift !== event.shiftKey || chord.alt !== event.altKey)
    return null;
  const keys = eventKeys(event);
  if (chord.key === '{n}') {
    const digit = keys.find((key) => /^[1-9]$/.test(key));
    return digit ? Number(digit) : null;
  }
  return keys.includes(chord.key) ? 0 : null;
}

/** Whether two scopes can receive the same key event (mirrors `crates/core/src/keybindings.rs::overlap`). */
function scopesOverlap(a: KeyScope, b: KeyScope): boolean {
  const global = (scope: KeyScope) => scope === 'app' || scope === 'menu';
  return a === b || global(a) || global(b);
}

function rawChords(
  config: Config,
  table: Record<string, string[]> | undefined,
  action: KeyAction,
): string[] | undefined {
  const known = table?.[action];
  if (known) return known.filter(Boolean);
  const legacy = config.keys[action];
  if (legacy !== undefined) return [legacy].filter(Boolean);
  return undefined;
}

/**
 * The chords bound to `action`: the host's `keybindings.toml` table (its
 * `bindings`, spelled with `mod`, from a host older than `ctrl` meaning
 * Control), or, from a host that predates the file, its `keys` over the
 * built-in defaults. A built-in default the host does not know never takes a
 * chord the host binds to another action; on Linux and Windows, where Command
 * and Control are the same modifier, a `yields` default also gives way to an
 * explicit override on an overlapping action with the same platform chord.
 */
export function chords(config: Config, action: KeyAction): string[] {
  const table = config.keybindings?.chords ?? config.keybindings?.bindings;
  const known = rawChords(config, table, action);
  if (known) {
    if (!separateControl() && REGISTRY[action].yields) {
      const defaults = new Set(REGISTRY[action].keys.flatMap(spellings));
      const scope = REGISTRY[action].scope as KeyScope;
      const overrides = new Set<string>();
      for (const [other, meta] of KEY_ACTIONS) {
        if (other === action || !scopesOverlap(scope, meta.scope)) continue;
        const otherChords = rawChords(config, table, other);
        if (!otherChords) continue;
        const otherDefaults = new Set(meta.keys.flatMap(spellings));
        for (const chord of otherChords) {
          const spelled = spellings(chord);
          if (!spelled.some((each) => otherDefaults.has(each))) {
            for (const each of spelled) overrides.add(each);
          }
        }
      }
      if (overrides.size > 0) {
        return known.filter(
          (chord) =>
            !spellings(chord).some((each) => defaults.has(each)) ||
            !spellings(chord).some((each) => overrides.has(each)),
        );
      }
    }
    return known;
  }
  const taken = new Set(
    (table ? Object.values(table).flat() : Object.values(config.keys))
      .filter(Boolean)
      .flatMap(spellings),
  );
  return keybindings[action].keys.filter(
    (chord) => chord && !spellings(chord).some((each) => taken.has(each)),
  );
}

const NUMBERED_DIGITS = ['1', '2', '3', '4', '5', '6', '7', '8', '9'];

/**
 * Every way `text` can be pressed on this platform. On macOS Command and Control
 * are distinct; on Linux and Windows both mean Control. Expands `{n}` to `1`–`9`
 * so numbered defaults yield to single-digit overrides cleanly.
 */
function spellings(text: string): string[] {
  const { cmd, ctrl, shift, alt, key } = parseChord(text);
  const mod = separateControl() ? `${cmd}|${ctrl}` : `${cmd || ctrl}`;
  const keys = key === '{n}' ? NUMBERED_DIGITS : [key];
  return keys.flatMap((each) => {
    const other = shift ? shiftedCounterpart(each) : undefined;
    return [each, ...(other ? [other] : [])].map((k) => `${mod}|${shift}|${alt}|${k}`);
  });
}

/**
 * How `event` matches `action`: `exact` through a chord spelled as the
 * reported character, `other` through the key's other character, or not at
 * all. The host compares chords as spelled, so both spellings may be bound
 * to different actions, as they could before clients matched either; the
 * exact one keeps the action it reached in builds that matched literally.
 */
function hit(
  config: Config,
  action: KeyAction,
  event: KeyboardEvent,
): { exact: boolean; n: number } | null {
  const reported = eventKey(event);
  let other: { exact: boolean; n: number } | null = null;
  for (const text of chords(config, action)) {
    const chord = parseChord(text);
    const n = matches(chord, event);
    if (n === null) continue;
    if (chord.key === reported || (chord.key === '{n}' && reported === String(n)))
      return { exact: true, n };
    other ??= { exact: false, n };
  }
  return other;
}

/**
 * Whether another action whose scope overlaps `action`'s matches `event`
 * through the reported character. Scopes overlap as the host's conflict
 * check has it: when equal, or when either works everywhere.
 */
function exactElsewhere(config: Config, action: KeyAction, event: KeyboardEvent): boolean {
  const scope = keybindings[action].scope as KeyScope;
  return KEY_ACTIONS.some(
    ([other, meta]) =>
      other !== action && scopesOverlap(scope, meta.scope) && hit(config, other, event)?.exact,
  );
}

/** Keydowns that stand for an action whatever its chords are. */
const sent = new WeakMap<KeyboardEvent, KeyAction>();

/** Whether `event` was synthesized by `runAction` or `send` rather than pressed on the keyboard. */
export function isSentAction(event: KeyboardEvent): boolean {
  return sent.has(event);
}

/**
 * Runs `action` as pressing its shortcut would, bound or not: every shortcut
 * listener on the window reads the keydown as that action's.
 * Returns whether a listener took it. `pressed` says a shortcut the user pressed is passed on
 * as this action, not run from a menu or the palette.
 */
export function runAction(action: KeyAction, pressed = false): boolean {
  const event = new KeyboardEvent('keydown', { key: 'Unidentified', cancelable: true });
  sent.set(event, action);
  if (pressed) passedOn.add(event);
  return !window.dispatchEvent(event);
}

/** Sent actions that stand for a key the user pressed, which another shortcut passed on. */
const passedOn = new WeakSet<KeyboardEvent>();

/** Whether `event` is a pressed shortcut passed on as another action (`runAction`'s `pressed`). */
export function isPassedOnKey(event: KeyboardEvent): boolean {
  return passedOn.has(event);
}

/**
 * Whether `event` is one of `action`'s chords. A match through the key's
 * other character yields to an overlapping action that matches the
 * reported character.
 */
export function pressed(config: Config, action: KeyAction, event: KeyboardEvent): boolean {
  const run = sent.get(event);
  if (run) return run === action;
  const found = hit(config, action, event);
  return !!found && (found.exact || !exactElsewhere(config, action, event));
}

/**
 * Runs a command that opens a place (a page, view, dialog, or input): if
 * already showing, does nothing; otherwise opens it. Prevents default on
 * keyboard events either way. Returns whether it opened.
 */
export function openPlace(
  asked: KeyboardEvent | 'menu',
  showing: boolean,
  open: () => boolean | void,
): boolean {
  if (asked !== 'menu') asked.preventDefault();
  if (showing) return false;
  if (open() === false) return false;
  return true;
}

/**
 * Applies a matched `newline` chord in a message box. A plain Enter already
 * breaks the line natively; any other chord inserts the break through the
 * browser's own edit, so the box's input handling and undo history see it.
 */
export function insertNewline(event: {
  key: string;
  metaKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
  preventDefault(): void;
}) {
  if (event.key === 'Enter' && !event.metaKey && !event.ctrlKey && !event.altKey) return;
  event.preventDefault();
  document.execCommand('insertText', false, '\n');
}

/**
 * Runs `action` as its shortcut would: a key event that names the action goes
 * to the focused element, and every handler that reads `resolve` answers it.
 */
export function send(action: KeyAction) {
  const event = new KeyboardEvent('keydown', { bubbles: true, cancelable: true });
  sent.set(event, action);
  (document.activeElement ?? document.body).dispatchEvent(event);
}

/**
 * App-level menu-scoped actions that rely on native menu accelerators on macOS
 * and resolve directly in the window on Linux and Windows (where there is no native menu bar).
 * File actions (`open_file`, `quick_open`, `save`, `close_tab`) stay on `pressed()`.
 */
const CUSTOM_HEADER_MENU_ACTIONS = new Set<KeyAction>([
  'settings',
  'stop_all',
  'refresh_thread',
  'refresh_all',
]);

/**
 * Whether `event` is one of the displaced menu shortcuts (every `scope: "menu"`
 * action plus `Ctrl+Q`) that native menu accelerators intercept on macOS.
 */
export function isDisplacedMenuShortcut(config: Config, event: KeyboardEvent): boolean {
  if (
    event.ctrlKey &&
    !event.metaKey &&
    !event.altKey &&
    !event.shiftKey &&
    event.key.toLowerCase() === 'q'
  ) {
    return true;
  }
  return KEY_ACTIONS.some(
    ([action, { scope }]) => scope === 'menu' && pressed(config, action, event),
  );
}

export function resolve(
  config: Config,
  event: KeyboardEvent,
): { action: KeyAction; n: number } | null {
  const run = sent.get(event);
  if (run) return { action: run, n: 0 };
  const isFunctionKey = /^f(?:[1-9]|1\d|2[0-4])$/i.test(event.key);
  if (
    !event.metaKey &&
    !event.ctrlKey &&
    !event.altKey &&
    !isFunctionKey &&
    event.target &&
    event.target instanceof Element &&
    event.target.closest(
      'input, textarea, select, [contenteditable]:not([contenteditable="false"])',
    )
  )
    return null;
  const includeMenu = hasCustomHeader();
  let other: { action: KeyAction; n: number } | null = null;
  for (const [action, { scope }] of KEY_ACTIONS) {
    if (
      scope !== 'app' &&
      !(includeMenu && scope === 'menu' && CUSTOM_HEADER_MENU_ACTIONS.has(action))
    ) {
      continue;
    }
    const found = hit(config, action, event);
    if (!found) continue;
    if (found.exact) return { action, n: found.n };
    other ??= { action, n: found.n };
  }
  return other && !exactElsewhere(config, other.action, event) ? other : null;
}

export function recordedChord(event: KeyboardEvent, action: KeyAction): string | null {
  if (
    event.repeat ||
    imeKey(event) ||
    ['Meta', 'Control', 'Shift', 'Alt', 'AltGraph', 'CapsLock', 'Dead', 'Unidentified'].includes(
      event.key,
    )
  )
    return null;
  const key = eventKey(event);
  const numbered = !!REGISTRY[action].numbered;
  if (numbered && !/^[1-9]$/.test(key)) return null;
  const separate = separateControl();
  return [
    ...(event.metaKey || (!separate && event.ctrlKey) ? ['cmd'] : []),
    ...(separate && event.ctrlKey ? ['ctrl'] : []),
    ...(event.shiftKey ? ['shift'] : []),
    ...(event.altKey ? ['alt'] : []),
    numbered ? '{n}' : key,
  ].join('+');
}

export function label(config: Config, action: KeyAction): string {
  return chordLabel(chords(config, action)[0] ?? '');
}

/** Formats the concrete `n`-th chord (1–9) for a numbered action (`⌘1`, `Ctrl+1`, etc.), or `""` if unbound. */
export function numberedLabel(config: Config, action: KeyAction, n: number): string {
  if (n < 1 || n > 9) return '';
  const first = chords(config, action)[0];
  if (!first || !first.includes('{n}')) return '';
  return chordLabel(first.replace('{n}', String(n)));
}

export function chordLabel(text: string): string {
  if (!text) return '';
  const mac = separateControl();
  const chord = parseChord(text);
  return [
    ...(mac && chord.ctrl ? ['ctrl'] : []),
    ...(chord.cmd || (!mac && chord.ctrl) ? ['cmd'] : []),
    ...(chord.shift ? ['shift'] : []),
    ...(chord.alt ? ['alt'] : []),
    chord.key,
  ]
    .map((part) => {
      switch (part) {
        case 'ctrl':
          return '⌃';
        case 'cmd':
          return mac ? '⌘' : 'Ctrl';
        case 'shift':
          return '⇧';
        case 'alt':
          return mac ? '⌥' : 'Alt';
        case 'arrowup':
          return '↑';
        case 'arrowdown':
          return '↓';
        case 'arrowleft':
          return '←';
        case 'arrowright':
          return '→';
        case 'space':
          return 'Space';
        case 'enter':
          return '↵';
        case 'tab':
          return 'Tab';
        case 'escape':
          return 'Esc';
        case 'backspace':
          return mac ? '⌫' : 'Backspace';
        case '{n}':
          return '1–9';
        default:
          return part.toUpperCase();
      }
    })
    .join(mac ? '' : '+');
}

const OPEN_DIALOG_SELECTOR = 'dialog[open], [aria-modal="true"], [role="dialog"]';

function isDialogVisible(el: Element): boolean {
  if (el.hasAttribute('hidden')) return false;
  if (typeof el.checkVisibility === 'function')
    return el.checkVisibility({ visibilityProperty: true });
  // Fallback for environments without `checkVisibility` (macOS 14.0 WebKit and jsdom).
  // In jsdom, `[popover]:not(:popover-open)` forces `display: none` even when a test
  // simulates opening a popover via its trigger's `aria-expanded="true"`.
  const simulatedOpenPopover =
    el.hasAttribute('popover') &&
    typeof (el as HTMLElement).showPopover !== 'function' &&
    Boolean(el.id) &&
    [...el.ownerDocument.querySelectorAll('[popovertarget]')].some(
      (node) =>
        node.getAttribute('popovertarget') === el.id &&
        node.getAttribute('aria-expanded') === 'true',
    );
  const start = simulatedOpenPopover ? el.parentElement : el;
  for (let part: Element | null = start; part; part = part.parentElement) {
    const style = getComputedStyle(part);
    if (part.hasAttribute('hidden') || style.display === 'none' || style.visibility === 'hidden')
      return false;
  }
  return true;
}

/**
 * Whether an open, visible dialog or modal overlay is currently on screen.
 * Excludes closed HTML `[popover]` elements (such as permanently mounted
 * sidebar PR or status-bar popovers) and hidden elements/ancestors.
 */
export function hasOpenDialog(doc: Document = window.document): boolean {
  for (const el of doc.querySelectorAll(OPEN_DIALOG_SELECTOR)) {
    if (isDialogVisible(el)) return true;
  }
  return false;
}

/**
 * Whether a keydown belongs to an input method (IME), such as the Enter that
 * confirms a Chinese or Japanese candidate. WebKit fires `compositionend`
 * before that keydown, so `isComposing` is already false; `keyCode` 229 still
 * marks it.
 */
export function imeKey(event: { isComposing: boolean; keyCode: number }) {
  return event.isComposing || event.keyCode === 229;
}
