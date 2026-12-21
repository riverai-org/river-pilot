import {
  chordLabel,
  chords,
  isMac,
  isSentAction,
  label,
  matches,
  parseChord,
  pressed,
} from './keys';
import { storedPreference } from './storedPreference';
import type { Config } from './types';

/**
 * How Enter behaves in message boxes (Settings → Agent → Messages):
 * - `'enter'` (default): Enter sends, Shift+Enter inserts a new line (follows `keybindings.toml`).
 * - `'multiline'`: Enter sends single-line prompts; once the draft has a line break, Enter inserts
 *   a new line and ⌘/Ctrl+Enter sends.
 * - `'mod_enter'`: Enter always inserts a new line and ⌘/Ctrl+Enter sends.
 */
export type SendMessageMode = 'enter' | 'multiline' | 'mod_enter';

/** Local-storage key for the Send message preference (registered in `KEPT_STORAGE`). */
export const SEND_MESSAGE_STORAGE_KEY = 'river-pilot-send-message';

const MOD_ENTER_CHORD = parseChord('cmd+enter');

export function parseSendMessageMode(saved: string | null): SendMessageMode {
  if (saved === 'multiline' || saved === 'mod_enter') return saved;
  return 'enter';
}

/** Per-device preference for when Enter sends a message vs. inserts a new line. */
export const sendMessageMode = storedPreference<SendMessageMode>(
  SEND_MESSAGE_STORAGE_KEY,
  parseSendMessageMode,
);

/** Dropdown options for Settings → Agent → Messages, with platform-aware modifier labels. */
export function sendMessageOptions(
  mac = isMac(),
): readonly { value: SendMessageMode; label: string }[] {
  const mod = mac ? '⌘' : 'Ctrl';
  return [
    { value: 'enter', label: 'Enter' },
    { value: 'multiline', label: `${mod} + Enter for multiline prompts` },
    { value: 'mod_enter', label: `${mod} + Enter always` },
  ];
}

/** Whether `text` contains an explicit line break (ignoring visual soft-wrapping). */
export function hasLineBreak(text: string): boolean {
  return text.includes('\n') || text.includes('\r');
}

/** Whether `event` is the platform send chord (`⌘+Enter` on macOS, `Ctrl+Enter` elsewhere). */
export function isModEnter(event: KeyboardEvent): boolean {
  return matches(MOD_ENTER_CHORD, event) !== null;
}

/**
 * Classifies a message-box `keydown` into `'send'`, `'newline'`, or `null`.
 *
 * In `'enter'` (default) mode this delegates directly to `keybindings.toml` (`send` / `newline`).
 * In `'multiline'` and `'mod_enter'` modes plain Enter, Shift+Enter, and ⌘/Ctrl+Enter follow the
 * chosen setting while preserving any other custom chords configured in `keybindings.toml`.
 */
export function resolveMessageKey(
  config: Config,
  mode: SendMessageMode,
  text: string,
  event: KeyboardEvent,
): 'send' | 'newline' | null {
  if (isSentAction(event) || mode === 'enter') {
    if (pressed(config, 'send', event)) return 'send';
    if (pressed(config, 'newline', event)) return 'newline';
    return null;
  }
  const isEnter = event.key.toLowerCase() === 'enter';
  if (isEnter && !event.metaKey && !event.ctrlKey && !event.altKey) {
    if (event.shiftKey) return 'newline';
    return mode === 'mod_enter' || hasLineBreak(text) ? 'newline' : 'send';
  }
  if (isModEnter(event)) return 'send';
  if (pressed(config, 'send', event)) return 'send';
  if (pressed(config, 'newline', event)) return 'newline';
  return null;
}

function chordOverlaps(a: string, b: string): boolean {
  const left = parseChord(a);
  const right = parseChord(b);
  const asEvent = (chord: ReturnType<typeof parseChord>) =>
    ({
      key: chord.key === 'space' ? ' ' : chord.key,
      code: '',
      metaKey: isMac() ? chord.cmd : chord.cmd || chord.ctrl,
      ctrlKey: isMac() ? chord.ctrl : chord.cmd || chord.ctrl,
      shiftKey: chord.shift,
      altKey: chord.alt,
    }) as KeyboardEvent;
  return matches(right, asEvent(left)) !== null || matches(left, asEvent(right)) !== null;
}

function isPlainOrShiftEnter(text: string): boolean {
  const { cmd, ctrl, alt, key } = parseChord(text);
  return !cmd && !ctrl && !alt && key === 'enter';
}

/**
 * Shortcut label shown in the turn-running `.composer-hint` line.
 * Mirrors the composer's precedence: excludes chords captured by an enabled
 * `send_after_turn` binding (including shifted-key aliases via `keys.ts::matches`)
 * and falls back to any remaining effective send chord.
 */
export function effectiveSendKeyLabel(config: Config, mode: SendMessageMode, text: string): string {
  const queued = config.sendAfterTurn?.enabled ? chords(config, 'send_after_turn') : [];
  const candidates =
    mode === 'enter'
      ? chords(config, 'send')
      : [
          ...(mode === 'multiline' && !hasLineBreak(text) ? ['enter'] : []),
          'cmd+enter',
          ...chords(config, 'send').filter((chord) => !isPlainOrShiftEnter(chord)),
        ];
  const chosen = candidates.find(
    (chord) => !queued.some((queuedChord) => chordOverlaps(chord, queuedChord)),
  );
  return chosen ? chordLabel(chosen) : '';
}

/** Shortcut labels shown in `QuestionCard`'s `.question-key-hint` line. */
export function questionKeyHintParts(config: Config, mode: SendMessageMode): string[] {
  const sendHint =
    mode === 'enter'
      ? label(config, 'send')
      : mode === 'mod_enter'
        ? chordLabel('cmd+enter')
        : `${chordLabel('enter')} / ${chordLabel('cmd+enter')}`;
  const newlineHint =
    mode === 'enter'
      ? label(config, 'newline')
      : mode === 'mod_enter'
        ? chordLabel('enter')
        : chordLabel('shift+enter');
  return [sendHint && `${sendHint} to send`, newlineHint && `${newlineHint} for a new line`].filter(
    Boolean,
  );
}
