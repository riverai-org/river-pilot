// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  chordLabel,
  chords,
  hasOpenDialog,
  label,
  numberedLabel,
  pressed,
  recordedChord,
  resolve,
} from '../src/keys';
import { defaultConfig, type KeyAction } from '../src/types';

afterEach(() => vi.unstubAllGlobals());

it.each([
  ['MacIntel', '⌘'],
  ['Linux x86_64', 'Ctrl+'],
])('renders platform modifiers on %s without changing matching', (platform, symbol) => {
  vi.stubGlobal('navigator', { platform });
  const chord = 'mod+k';
  const custom = { ...defaultConfig, keys: { cycle_context: chord } };
  expect(label(custom, 'cycle_context')).toBe(`${symbol}K`);
  expect(resolve(custom, key({ key: 'k', code: 'KeyK', altKey: false }))).toEqual({
    action: 'cycle_context',
    n: 0,
  });
});

const config = {
  ...defaultConfig,
  keys: {
    open_work_log: 'mod+alt+l',
    open_plans: 'mod+alt+p',
    open_prs: 'mod+alt+r',
  },
};

function key(overrides: Partial<KeyboardEvent>): KeyboardEvent {
  return {
    key: 'p',
    code: 'KeyP',
    metaKey: true,
    ctrlKey: false,
    altKey: true,
    shiftKey: false,
    ...overrides,
  } as KeyboardEvent;
}

describe('model shortcuts', () => {
  const cycling = {
    ...defaultConfig,
    keys: { cycle_effort: 'mod+.', cycle_context: "mod+'" },
  };

  it.each([
    ['?', 'Slash', true, 'cycle_favorite_model'],
    ['.', 'Period', false, 'cycle_effort'],
    ["'", 'Quote', false, 'cycle_context'],
  ])('resolves %s with Cmd or Ctrl', (character, code, shiftKey, action) => {
    for (const metaKey of [true, false]) {
      const event = key({
        key: character,
        code,
        altKey: false,
        shiftKey,
        metaKey,
        ctrlKey: !metaKey,
      });
      expect(resolve(cycling, event)).toEqual({ action, n: 0 });
      expect(resolve(cycling, { ...event, metaKey: false, ctrlKey: false })).toBeNull();
      expect(resolve(cycling, { ...event, shiftKey: !shiftKey })).toBeNull();
    }
  });

  it('honors remapping and disabling', () => {
    const custom = { ...cycling, keys: { cycle_effort: 'mod+e', cycle_context: '' } };
    expect(resolve(custom, key({ key: '.', code: 'Period', altKey: false }))).toBeNull();
    expect(resolve(custom, key({ key: 'e', code: 'KeyE', altKey: false }))).toEqual({
      action: 'cycle_effort',
      n: 0,
    });
    expect(
      resolve(custom, key({ key: '"', code: 'Quote', altKey: false, shiftKey: true })),
    ).toBeNull();
  });
});

it('keeps host selection and the model picker separate from favorites', () => {
  expect(resolve(defaultConfig, key({ key: ';', code: 'Semicolon', altKey: false }))).toEqual({
    action: 'cycle_host',
    n: 0,
  });
  expect(resolve(defaultConfig, key({ key: '/', code: 'Slash', altKey: false }))).toEqual({
    action: 'model_palette',
    n: 0,
  });
  // macOS reports ⌘⇧/ as "/", other platforms as "?", and a WebDriver
  // synthesizes "?" with the character as its code. Either spelling of a
  // shifted chord matches every report, so the default keeps its spelling
  // and no chord it did not reserve before becomes a conflict.
  const macos = key({ key: '/', code: 'Slash', shiftKey: true, altKey: false });
  const other = key({ key: '?', code: 'Slash', shiftKey: true, altKey: false });
  const driver = key({ key: '?', code: '?', shiftKey: true, altKey: false });
  for (const event of [macos, other, driver]) {
    expect(resolve(defaultConfig, event)).toEqual({ action: 'cycle_favorite_model', n: 0 });
    for (const chord of ['mod+shift+/', 'mod+shift+?']) {
      expect(resolve({ ...defaultConfig, keys: { cycle_favorite_model: chord } }, event)).toEqual({
        action: 'cycle_favorite_model',
        n: 0,
      });
    }
    expect(resolve({ ...defaultConfig, keys: { cycle_favorite_model: '' } }, event)).toBeNull();
  }
  expect(chords(defaultConfig, 'cycle_favorite_model')).toEqual(['cmd+shift+?']);
  expect(recordedChord(other, 'cycle_favorite_model')).toBe('cmd+shift+?');
  // A chord recorded on macOS spells the reported key and resolves the same event.
  expect(recordedChord(macos, 'cycle_favorite_model')).toBe('cmd+shift+/');
  expect(
    resolve({ ...defaultConfig, keys: { cycle_favorite_model: 'mod+shift+/' } }, macos),
  ).toEqual({ action: 'cycle_favorite_model', n: 0 });
  // The reported character decides, not the physical key: on a German layout
  // ⌘⇧ß types "?" and the key at the US slash position types "_".
  expect(
    resolve(defaultConfig, key({ key: '?', code: 'Minus', shiftKey: true, altKey: false })),
  ).toEqual({ action: 'cycle_favorite_model', n: 0 });
  expect(
    resolve(defaultConfig, key({ key: '_', code: 'Slash', shiftKey: true, altKey: false })),
  ).toBeNull();
  expect(
    resolve(
      { ...defaultConfig, keys: { cycle_favorite_model: 'mod+j' } },
      key({ key: 'j', code: 'KeyJ', altKey: false }),
    ),
  ).toEqual({
    action: 'cycle_favorite_model',
    n: 0,
  });
});

it('keeps the distinct spellings a host from before their equivalence accepted', () => {
  // Such a host's conflict check let both spellings bind different actions;
  // the one spelled as the reported character keeps the action it reached.
  const macos = key({ key: '/', code: 'Slash', shiftKey: true, altKey: false });
  const other = key({ key: '?', code: 'Slash', shiftKey: true, altKey: false });
  const older = {
    ...defaultConfig,
    keys: { cycle_favorite_model: 'mod+shift+?', open_daily: 'mod+shift+/' },
  };
  expect(resolve(older, macos)).toEqual({ action: 'open_daily', n: 0 });
  expect(resolve(older, other)).toEqual({ action: 'cycle_favorite_model', n: 0 });
  // A numbered chord is exact only for a reported digit.
  const numbered = {
    ...defaultConfig,
    keys: { select_thread: 'mod+shift+{n}', open_daily: 'mod+shift+!' },
  };
  expect(
    resolve(numbered, key({ key: '!', code: 'Digit1', shiftKey: true, altKey: false })),
  ).toEqual({ action: 'open_daily', n: 0 });
  expect(
    resolve(numbered, key({ key: '1', code: 'Digit1', shiftKey: true, altKey: false })),
  ).toEqual({ action: 'select_thread', n: 1 });
  // Scoped actions, which the composer checks one at a time, yield the same way.
  const composer = { ...defaultConfig, keys: { send: 'shift+/', newline: 'shift+?' } };
  const plain = { metaKey: false, altKey: false, shiftKey: true, code: 'Slash' };
  const question = key({ ...plain, key: '?' });
  const slash = key({ ...plain, key: '/' });
  expect(pressed(composer, 'send', question)).toBe(false);
  expect(pressed(composer, 'newline', question)).toBe(true);
  expect(pressed(composer, 'send', slash)).toBe(true);
  expect(pressed(composer, 'newline', slash)).toBe(false);
  // Without a competing exact spelling in the scope, the other character matches.
  expect(pressed({ ...defaultConfig, keys: { send: 'shift+/' } }, 'send', question)).toBe(true);
  // An app action overlaps every scope, as in the host's conflict check: the
  // composer's alias yields to it, and its alias yields to the composer's.
  const overlapping = {
    ...defaultConfig,
    keys: { cycle_favorite_model: '', send: 'mod+shift+/', open_daily: 'mod+shift+?' },
  };
  const modified = { altKey: false, shiftKey: true, code: 'Slash' };
  expect(pressed(overlapping, 'send', key({ ...modified, key: '?' }))).toBe(false);
  expect(resolve(overlapping, key({ ...modified, key: '?' }))).toEqual({
    action: 'open_daily',
    n: 0,
  });
  expect(pressed(overlapping, 'send', key({ ...modified, key: '/' }))).toBe(true);
  expect(resolve(overlapping, key({ ...modified, key: '/' }))).toBeNull();
  // Two local scopes stay independent.
  expect(
    pressed(
      { ...defaultConfig, keys: { send: 'shift+/', daily_indent: 'shift+?' } },
      'send',
      question,
    ),
  ).toBe(true);
});

describe('shortcuts while editing', () => {
  it.each(['input', 'textarea', 'select', 'div'])(
    'keeps bare letters and numbers in %s instead of running shortcuts',
    (tag) => {
      const target = document.createElement(tag);
      if (tag === 'div') target.setAttribute('contenteditable', 'true');
      const custom = { ...defaultConfig, keys: { new_thread: 'n', select_thread: '{n}' } };
      expect(resolve(custom, key({ key: 'n', metaKey: false, altKey: false, target }))).toBeNull();
      expect(resolve(custom, key({ key: '3', metaKey: false, altKey: false, target }))).toBeNull();
      expect(
        resolve(
          { ...custom, keys: { new_thread: 'mod+n' } },
          key({ key: 'n', altKey: false, target }),
        ),
      ).toEqual({ action: 'new_thread', n: 0 });
    },
  );

  it('keeps bare shortcuts available outside editors', () => {
    const custom = { ...defaultConfig, keys: { new_thread: 'n' } };
    expect(
      resolve(
        custom,
        key({ key: 'n', metaKey: false, altKey: false, target: document.createElement('button') }),
      ),
    ).toEqual({ action: 'new_thread', n: 0 });
  });

  it('protects nested contenteditable text', () => {
    const editor = document.createElement('div');
    editor.setAttribute('contenteditable', 'true');
    const target = document.createElement('span');
    editor.append(target);
    expect(
      resolve(
        { ...defaultConfig, keys: { new_thread: 'n' } },
        key({ key: 'n', metaKey: false, altKey: false, target }),
      ),
    ).toBeNull();
  });
});

describe('shortcut recording', () => {
  it.each([
    { key: 'K', code: 'KeyK', shiftKey: true, altKey: false },
    { key: 'π', code: 'KeyP' },
    { key: 'π', code: 'KeyP', altKey: false },
    { key: "'", code: 'Quote', altKey: false },
    { key: '+', code: 'Equal', shiftKey: true, altKey: false },
    { key: 'ArrowUp', code: 'ArrowUp', altKey: false },
    { key: ' ', code: 'Space', altKey: false, metaKey: false, ctrlKey: true },
  ])('records a chord that resolves the same event: $key', (overrides) => {
    const event = key(overrides);
    const chord = recordedChord(event, 'new_thread');
    expect(chord).not.toBeNull();
    expect(resolve({ ...defaultConfig, keys: { new_thread: chord! } }, event)).toEqual({
      action: 'new_thread',
      n: 0,
    });
  });

  it.each(['Meta', 'Control', 'Alt', 'Shift', 'Dead', 'Unidentified'])(
    'does not record %s alone',
    (character) => {
      expect(recordedChord(key({ key: character }), 'new_thread')).toBeNull();
    },
  );

  it('ignores composition and repeats', () => {
    expect(recordedChord(key({ repeat: true }), 'new_thread')).toBeNull();
    expect(recordedChord(key({ isComposing: true }), 'new_thread')).toBeNull();
  });

  it('records number shortcuts as the whole {n} family for select_thread and go_to_tab', () => {
    for (const action of ['select_thread', 'go_to_tab'] as const) {
      const chord = recordedChord(key({ key: '3', altKey: false }), action);
      expect(chord).toBe('cmd+{n}');
      for (const n of [1, 5, 9]) {
        expect(
          resolve(
            {
              ...defaultConfig,
              keys: { select_thread: '', [action]: chord! },
            },
            key({ key: String(n), altKey: false }),
          ),
        ).toEqual({ action, n });
      }
      expect(recordedChord(key({ key: 'k' }), action)).toBeNull();
    }
  });

  it('matches a shifted key under either of its characters', () => {
    // ⌘⇧= is "=" on macOS and "+" elsewhere; both zoom in.
    for (const character of ['=', '+']) {
      expect(
        resolve(
          defaultConfig,
          key({ key: character, code: 'Equal', shiftKey: true, altKey: false }),
        ),
      ).toEqual({ action: 'zoom_in', n: 0 });
    }
    // Without Shift the reported key alone decides: ⌘= and the keypad plus.
    expect(resolve(defaultConfig, key({ key: '=', code: 'Equal', altKey: false }))).toEqual({
      action: 'zoom_in',
      n: 0,
    });
    expect(resolve(defaultConfig, key({ key: '+', code: 'NumpadAdd', altKey: false }))).toEqual({
      action: 'zoom_in',
      n: 0,
    });
    // A shifted digit chord selects the thread from the key, not its symbol.
    const numbered = { ...defaultConfig, keys: { select_thread: 'mod+shift+{n}' } };
    expect(
      resolve(numbered, key({ key: '!', code: 'Digit1', shiftKey: true, altKey: false })),
    ).toEqual({ action: 'select_thread', n: 1 });
    expect(
      resolve(numbered, key({ key: '1', code: 'Digit1', shiftKey: true, altKey: false })),
    ).toEqual({ action: 'select_thread', n: 1 });
    // Letters and named keys keep their reported value.
    expect(
      resolve(
        { ...defaultConfig, keys: { new_thread: 'mod+shift+k' } },
        key({ key: 'K', code: 'KeyK', shiftKey: true, altKey: false }),
      ),
    ).toEqual({ action: 'new_thread', n: 0 });
  });

  it('labels plus and space without losing the key', () => {
    vi.stubGlobal('navigator', { platform: 'MacIntel' });
    expect(chordLabel('mod+shift++')).toBe('⌘⇧+');
    expect(chordLabel('mod+ ')).toBe('⌘Space');
  });
});

describe('workspace shortcuts', () => {
  it.each([
    ['¬', 'KeyL', 'open_work_log'],
    ['π', 'KeyP', 'open_plans'],
    ['®', 'KeyR', 'open_prs'],
  ])('resolves macOS Option character %s', (character, code, action) => {
    expect(resolve(config, key({ key: character, code }))).toEqual({ action, n: 0 });
  });

  it('supports Ctrl+Alt without claiming unmodified, typing, or standard file shortcuts', () => {
    expect(resolve(config, key({ metaKey: false, ctrlKey: true }))).toEqual({
      action: 'open_plans',
      n: 0,
    });
    expect(resolve(config, key({ metaKey: false }))).toBeNull();
    expect(resolve(config, key({ altKey: false }))).toBeNull();
    expect(resolve(config, key({ shiftKey: true }))).toBeNull();
  });

  it('honors remapping and disabling without changing ordinary layout-dependent keys', () => {
    const custom = { ...config, keys: { open_plans: 'mod+g', open_prs: '' } };
    expect(resolve(custom, key({}))).toBeNull();
    expect(resolve(custom, key({ key: '®', code: 'KeyR' }))).toBeNull();
    expect(resolve(custom, key({ key: 'g', code: 'KeyU', altKey: false }))).toEqual({
      action: 'open_plans',
      n: 0,
    });
  });
});

describe('keybindings.toml table', () => {
  const plain = { metaKey: false, altKey: false };

  it('uses the built-in defaults when the host sends no table', () => {
    expect(chords(defaultConfig, 'send')).toEqual(['enter', 'cmd+enter']);
    expect(chords(defaultConfig, 'stop')).toEqual(['cmd+\\']);
    expect(resolve(defaultConfig, key({ key: 'n', altKey: false }))).toEqual({
      action: 'new_thread',
      n: 0,
    });
    expect(resolve(defaultConfig, key({ key: '\\', altKey: false }))).toEqual({
      action: 'stop',
      n: 0,
    });
    expect(pressed(defaultConfig, 'send', key({ key: 'Enter', ...plain }))).toBe(true);
    expect(pressed(defaultConfig, 'send', key({ key: 'Enter', ...plain, shiftKey: true }))).toBe(
      false,
    );
  });

  it('follows the host table over the defaults', () => {
    const custom = {
      ...defaultConfig,
      keybindings: {
        bindings: { new_thread: ['mod+t'], stop: [], send: ['mod+enter'], newline: ['enter'] },
        errors: [],
      },
    };
    expect(resolve(custom, key({ key: 'n', altKey: false }))).toBeNull();
    expect(resolve(custom, key({ key: 't', altKey: false }))).toEqual({
      action: 'new_thread',
      n: 0,
    });
    expect(resolve(custom, key({ key: '\\', altKey: false }))).toBeNull();
    expect(pressed(custom, 'send', key({ key: 'Enter', ...plain }))).toBe(false);
    expect(pressed(custom, 'newline', key({ key: 'Enter', ...plain }))).toBe(true);
    expect(pressed(custom, 'send', key({ key: 'Enter', altKey: false }))).toBe(true);
    expect(label(custom, 'new_thread')).toMatch(/T$/);
  });

  it('never lets a default the host does not know take a chord the host binds', () => {
    const older = {
      ...defaultConfig,
      keybindings: { bindings: { open_daily: ['mod+shift+d'] }, errors: [] },
    };
    expect(chords(defaultConfig, 'new_debug_thread')).toEqual(['cmd+shift+d']);
    expect(chords(older, 'new_debug_thread')).toEqual([]);
    expect(resolve(older, key({ key: 'd', shiftKey: true, altKey: false }))).toEqual({
      action: 'open_daily',
      n: 0,
    });
    const legacy = { ...defaultConfig, keys: { ...defaultConfig.keys, open_daily: 'Cmd+Shift+D' } };
    expect(chords(legacy, 'new_debug_thread')).toEqual([]);
    expect(resolve(legacy, key({ key: 'd', shiftKey: true, altKey: false }))).toEqual({
      action: 'open_daily',
      n: 0,
    });
  });

  it('leaves native menu shortcuts out of window dispatch', () => {
    const save = key({ key: 's', altKey: false });
    expect(resolve(defaultConfig, save)).toBeNull();
    expect(pressed(defaultConfig, 'save', save)).toBe(true);
  });
});

describe('the command palette shortcut', () => {
  it('is ⌘K, in a text box too', () => {
    const k = key({
      key: 'k',
      code: 'KeyK',
      altKey: false,
      target: document.createElement('input'),
    });
    expect(resolve(defaultConfig, k)).toEqual({ action: 'command_palette', n: 0 });
  });

  it('gives way to a ⌘K the user bound before the palette had it', () => {
    const bound = { ...defaultConfig, keys: { stop: 'cmd+k' } };
    expect(chords(bound, 'command_palette')).toEqual([]);
    expect(resolve(bound, key({ key: 'k', code: 'KeyK', altKey: false }))).toEqual({
      action: 'stop',
      n: 0,
    });
  });
});

describe('Command and Control on macOS', () => {
  const plain = { metaKey: false, ctrlKey: false, altKey: false, shiftKey: false };
  const command = (overrides: Partial<KeyboardEvent>) =>
    key({ ...plain, metaKey: true, ...overrides });
  const control = (overrides: Partial<KeyboardEvent>) =>
    key({ ...plain, ctrlKey: true, ...overrides });
  const table = (chords: Partial<Record<KeyAction, string[]>>) => ({
    ...defaultConfig,
    keybindings: { chords, bindings: {}, errors: [] },
  });

  beforeEach(() => vi.stubGlobal('navigator', { platform: 'MacIntel' }));

  it('leaves a Control chord nothing is bound to to the system', () => {
    const composer = document.createElement('textarea');
    expect(resolve(defaultConfig, command({ key: 'n', code: 'KeyN' }))).toEqual({
      action: 'new_thread',
      n: 0,
    });
    expect(resolve(defaultConfig, control({ key: 'n', code: 'KeyN' }))).toBeNull();
    expect(resolve(defaultConfig, control({ key: '[', code: 'BracketLeft' }))).toBeNull();
    // ⌃E and ⌃A stay the system's line editing keys in the composer.
    expect(
      resolve(defaultConfig, control({ key: 'e', code: 'KeyE', target: composer })),
    ).toBeNull();
    expect(
      resolve(defaultConfig, control({ key: 'a', code: 'KeyA', target: composer })),
    ).toBeNull();
    expect(pressed(defaultConfig, 'send', control({ key: 'Enter', code: 'Enter' }))).toBe(false);
    expect(pressed(defaultConfig, 'send', command({ key: 'Enter', code: 'Enter' }))).toBe(true);
  });

  it('runs a Control chord where one is bound, beside the Command chord on the same key', () => {
    const config = table({ open_plans: ['ctrl+n'], new_thread: ['cmd+n'], send: ['ctrl+enter'] });
    expect(resolve(config, control({ key: 'n', code: 'KeyN' }))).toEqual({
      action: 'open_plans',
      n: 0,
    });
    expect(resolve(config, command({ key: 'n', code: 'KeyN' }))).toEqual({
      action: 'new_thread',
      n: 0,
    });
    expect(resolve(config, control({ key: 'n', code: 'KeyN', metaKey: true }))).toBeNull();
    expect(pressed(config, 'send', control({ key: 'Enter', code: 'Enter' }))).toBe(true);
    expect(pressed(config, 'send', command({ key: 'Enter', code: 'Enter' }))).toBe(false);
    const both = table({ open_plans: ['cmd+ctrl+n'] });
    expect(resolve(both, control({ key: 'n', code: 'KeyN', metaKey: true }))).toEqual({
      action: 'open_plans',
      n: 0,
    });
    expect(resolve(both, control({ key: 'n', code: 'KeyN' }))).toBeNull();
  });

  it('records and labels Command and Control apart', () => {
    expect(recordedChord(command({ key: 'k', code: 'KeyK' }), 'new_thread')).toBe('cmd+k');
    expect(recordedChord(control({ key: 'k', code: 'KeyK' }), 'new_thread')).toBe('ctrl+k');
    expect(
      recordedChord(
        control({ key: 'K', code: 'KeyK', metaKey: true, shiftKey: true }),
        'new_thread',
      ),
    ).toBe('cmd+ctrl+shift+k');
    expect(recordedChord(control({ key: '4', code: 'Digit4' }), 'select_thread')).toBe('ctrl+{n}');
    expect(chordLabel('ctrl+k')).toBe('⌃K');
    expect(chordLabel('cmd+ctrl+shift+k')).toBe('⌃⌘⇧K');
    expect(chordLabel('mod+k')).toBe('⌘K');
    // Each recorded chord resolves the event it came from, and only that.
    const event = control({ key: 'k', code: 'KeyK' });
    // The palette's own ⌘K is unbound here, so ⌘K reaching nothing shows ⌃K is not ⌘K.
    const config = table({
      new_thread: [recordedChord(event, 'new_thread')!],
      command_palette: [],
    });
    expect(resolve(config, event)).toEqual({ action: 'new_thread', n: 0 });
    expect(resolve(config, command({ key: 'k', code: 'KeyK' }))).toBeNull();
  });

  it('reads an older host’s table, where mod is Command, and prefers chords', () => {
    // A host from before `ctrl` meant Control sends only `bindings`.
    const older = {
      ...defaultConfig,
      keybindings: { bindings: { new_thread: ['mod+t'] }, errors: [] },
    };
    expect(chords(older, 'new_thread')).toEqual(['mod+t']);
    expect(label(older, 'new_thread')).toBe('⌘T');
    expect(resolve(older, command({ key: 't', code: 'KeyT' }))).toEqual({
      action: 'new_thread',
      n: 0,
    });
    expect(resolve(older, control({ key: 't', code: 'KeyT' }))).toBeNull();
    // A newer host sends both; `bindings` there is for older clients.
    const newer = {
      ...defaultConfig,
      keybindings: { chords: { new_thread: ['ctrl+t'] }, bindings: { new_thread: [] }, errors: [] },
    };
    expect(chords(newer, 'new_thread')).toEqual(['ctrl+t']);
    // A `ctrl` a host before keybindings.toml passes through is Control now.
    const legacy = { ...defaultConfig, keys: { new_thread: 'ctrl+t' } };
    expect(resolve(legacy, control({ key: 't', code: 'KeyT' }))).toEqual({
      action: 'new_thread',
      n: 0,
    });
  });
});

describe('Control elsewhere', () => {
  it('stands for Command, as there is no Command key', () => {
    vi.stubGlobal('navigator', { platform: 'Linux x86_64' });
    const event = key({ key: 'k', code: 'KeyK', metaKey: false, ctrlKey: true, altKey: false });
    expect(recordedChord(event, 'new_thread')).toBe('cmd+k');
    expect(chordLabel('cmd+k')).toBe('Ctrl+K');
    expect(chordLabel('ctrl+k')).toBe('Ctrl+K');
    for (const chord of ['cmd+k', 'ctrl+k', 'mod+k']) {
      expect(resolve({ ...defaultConfig, keys: { new_thread: chord } }, event)).toEqual({
        action: 'new_thread',
        n: 0,
      });
    }
  });

  it.each(['Linux x86_64', 'Win32'])(
    'resolves app-level menu shortcuts without claiming file menu shortcuts (%s)',
    (platform) => {
      vi.stubGlobal('navigator', { platform });
      document.documentElement.dataset.customHeader = '';
      try {
        const ctrl = (overrides: Partial<KeyboardEvent>) =>
          key({ metaKey: false, ctrlKey: true, altKey: false, shiftKey: false, ...overrides });
        expect(resolve(defaultConfig, ctrl({ key: ',', code: 'Comma' }))).toEqual({
          action: 'settings',
          n: 0,
        });
        expect(resolve(defaultConfig, ctrl({ key: 'r', code: 'KeyR' }))).toEqual({
          action: 'refresh_thread',
          n: 0,
        });
        expect(resolve(defaultConfig, ctrl({ key: 'R', code: 'KeyR', shiftKey: true }))).toEqual({
          action: 'refresh_all',
          n: 0,
        });
        expect(resolve(defaultConfig, ctrl({ key: '>', code: 'Period', shiftKey: true }))).toEqual({
          action: 'stop_all',
          n: 0,
        });
        // File actions remain handled by pressed() in RecordPane/editors so they never double-fire.
        expect(resolve(defaultConfig, ctrl({ key: 's', code: 'KeyS' }))).toBeNull();
        expect(resolve(defaultConfig, ctrl({ key: 'o', code: 'KeyO' }))).toBeNull();
        expect(resolve(defaultConfig, ctrl({ key: 'p', code: 'KeyP' }))).toBeNull();
        expect(resolve(defaultConfig, ctrl({ key: 'w', code: 'KeyW' }))).toBeNull();

        // Bare and shifted function-key menu bindings still resolve while an input is focused.
        const input = document.createElement('input');
        document.body.append(input);
        const fnConfig = {
          ...defaultConfig,
          keybindings: {
            chords: {
              refresh_thread: ['f5'],
              refresh_all: ['shift+f5'],
            },
            bindings: {},
            errors: [],
          },
        };
        const inInput = (overrides: Partial<KeyboardEvent>) =>
          key({
            metaKey: false,
            ctrlKey: false,
            altKey: false,
            shiftKey: false,
            target: input,
            ...overrides,
          });
        expect(resolve(fnConfig, inInput({ key: 'F5', code: 'F5' }))).toEqual({
          action: 'refresh_thread',
          n: 0,
        });
        expect(resolve(fnConfig, inInput({ key: 'F5', code: 'F5', shiftKey: true }))).toEqual({
          action: 'refresh_all',
          n: 0,
        });
        // Plain typing in inputs remains blocked.
        expect(resolve(fnConfig, inInput({ key: 'a', code: 'KeyA' }))).toBeNull();
        input.remove();
      } finally {
        delete document.documentElement.dataset.customHeader;
      }
    },
  );

  it.each(['Linux x86_64', 'Win32'])(
    'yields search_tabs cmd+shift+a to an existing ctrl+shift+a override on %s',
    (platform) => {
      vi.stubGlobal('navigator', { platform });
      const withHostChords = {
        ...defaultConfig,
        keybindings: {
          bindings: {},
          chords: {
            search_tabs: ['cmd+shift+a'],
            open_daily: ['ctrl+shift+a'],
          },
          errors: [],
        },
      };
      const ctrlShiftA = key({
        key: 'A',
        code: 'KeyA',
        metaKey: false,
        ctrlKey: true,
        shiftKey: true,
        altKey: false,
      });
      expect(chords(withHostChords, 'search_tabs')).toEqual([]);
      expect(label(withHostChords, 'search_tabs')).toBe('');
      expect(resolve(withHostChords, ctrlShiftA)).toEqual({ action: 'open_daily', n: 0 });

      // Non-canonically spelled default (e.g. mod+shift+a or shift+cmd+a) also yields.
      const respelledHost = {
        ...defaultConfig,
        keybindings: {
          bindings: {},
          chords: {
            search_tabs: ['mod+shift+a'],
            open_daily: ['shift+ctrl+a'],
          },
          errors: [],
        },
      };
      expect(chords(respelledHost, 'search_tabs')).toEqual([]);
      expect(resolve(respelledHost, ctrlShiftA)).toEqual({ action: 'open_daily', n: 0 });

      // Older host whose table does not list search_tabs also yields on fallback.
      const olderHost = {
        ...defaultConfig,
        keybindings: {
          bindings: { open_daily: ['ctrl+shift+a'] },
          errors: [],
        },
      };
      expect(chords(olderHost, 'search_tabs')).toEqual([]);
      expect(resolve(olderHost, ctrlShiftA)).toEqual({ action: 'open_daily', n: 0 });
    },
  );

  it('keeps cmd+shift+a for search_tabs and ctrl+shift+a for open_daily separate on macOS', () => {
    vi.stubGlobal('navigator', { platform: 'MacIntel' });
    const withHostChords = {
      ...defaultConfig,
      keybindings: {
        bindings: {},
        chords: {
          search_tabs: ['cmd+shift+a'],
          open_daily: ['ctrl+shift+a'],
        },
        errors: [],
      },
    };
    const cmdShiftA = key({
      key: 'a',
      code: 'KeyA',
      metaKey: true,
      ctrlKey: false,
      shiftKey: true,
      altKey: false,
    });
    const ctrlShiftA = key({
      key: 'a',
      code: 'KeyA',
      metaKey: false,
      ctrlKey: true,
      shiftKey: true,
      altKey: false,
    });
    expect(chords(withHostChords, 'search_tabs')).toEqual(['cmd+shift+a']);
    expect(resolve(withHostChords, cmdShiftA)).toEqual({ action: 'search_tabs', n: 0 });
    expect(resolve(withHostChords, ctrlShiftA)).toEqual({ action: 'open_daily', n: 0 });
  });

  it('defaults Cmd+1..9 to go_to_tab, unbinds select_thread, and formats numbered tab labels', () => {
    vi.stubGlobal('navigator', { platform: 'MacIntel' });
    expect(chords(defaultConfig, 'go_to_tab')).toEqual(['cmd+{n}']);
    expect(chords(defaultConfig, 'select_thread')).toEqual([]);
    expect(
      resolve(defaultConfig, key({ key: '2', code: 'Digit2', metaKey: true, altKey: false })),
    ).toEqual({ action: 'go_to_tab', n: 2 });
    expect(numberedLabel(defaultConfig, 'go_to_tab', 1)).toBe('⌘1');
    expect(numberedLabel(defaultConfig, 'go_to_tab', 9)).toBe('⌘9');
    expect(numberedLabel(defaultConfig, 'go_to_tab', 0)).toBe('');
    expect(numberedLabel(defaultConfig, 'go_to_tab', 10)).toBe('');
    expect(numberedLabel(defaultConfig, 'select_thread', 1)).toBe('');

    vi.stubGlobal('navigator', { platform: 'Linux x86_64' });
    expect(numberedLabel(defaultConfig, 'go_to_tab', 3)).toBe('Ctrl+3');
    const custom = {
      ...defaultConfig,
      keybindings: {
        chords: { go_to_tab: ['ctrl+shift+{n}'] },
        bindings: {},
        errors: [],
      },
    };
    expect(numberedLabel(custom, 'go_to_tab', 4)).toBe('Ctrl+⇧+4');
  });

  it.each(['Linux x86_64', 'Win32'])(
    'yields go_to_tab cmd+{n} to single-digit and numbered ctrl overrides on %s',
    (platform) => {
      vi.stubGlobal('navigator', { platform });
      const withSingleDigit = {
        ...defaultConfig,
        keybindings: {
          bindings: {},
          chords: {
            go_to_tab: ['cmd+{n}'],
            open_daily: ['ctrl+3'],
          },
          errors: [],
        },
      };
      const ctrl3 = key({
        key: '3',
        code: 'Digit3',
        metaKey: false,
        ctrlKey: true,
        shiftKey: false,
        altKey: false,
      });
      expect(chords(withSingleDigit, 'go_to_tab')).toEqual([]);
      expect(resolve(withSingleDigit, ctrl3)).toEqual({ action: 'open_daily', n: 0 });

      const withNumberedSelect = {
        ...defaultConfig,
        keybindings: {
          bindings: {},
          chords: {
            go_to_tab: ['cmd+{n}'],
            select_thread: ['ctrl+{n}'],
          },
          errors: [],
        },
      };
      expect(chords(withNumberedSelect, 'go_to_tab')).toEqual([]);
      expect(resolve(withNumberedSelect, ctrl3)).toEqual({ action: 'select_thread', n: 3 });

      // Older daemon that does not know go_to_tab keeps its select_thread binding without clash.
      const olderDaemon = {
        ...defaultConfig,
        keybindings: {
          bindings: { select_thread: ['mod+{n}'] },
          errors: [],
        },
      };
      expect(chords(olderDaemon, 'go_to_tab')).toEqual([]);
      expect(resolve(olderDaemon, ctrl3)).toEqual({ action: 'select_thread', n: 3 });

      // New daemon omits untouched go_to_tab from wire chords when open_daily = "ctrl+3" exists:
      // on Linux/Windows the fallback yields to open_daily; older pre-yields clients fall back to [].
      const deferredNewDaemon = {
        ...defaultConfig,
        keys: { open_daily: 'mod+3' },
        keybindings: {
          chords: { select_thread: [], open_daily: ['ctrl+3'] },
          bindings: { select_thread: [], go_to_tab: [], open_daily: ['mod+3'] },
          errors: [],
        },
      };
      expect(chords(deferredNewDaemon, 'go_to_tab')).toEqual([]);
      expect(resolve(deferredNewDaemon, ctrl3)).toEqual({ action: 'open_daily', n: 0 });
    },
  );

  it('keeps go_to_tab on Cmd+1..9 on macOS when wire chords defers it beside a ctrl+3 override', () => {
    vi.stubGlobal('navigator', { platform: 'MacIntel' });
    // Even though legacy `config.keys` flattens `ctrl+3` to `mod+3`, `table` (`chords`) is
    // authoritative so macOS keeps `⌘1–9` for go_to_tab and `⌃3` for open_daily.
    const deferredNewDaemon = {
      ...defaultConfig,
      keys: { open_daily: 'mod+3' },
      keybindings: {
        chords: { select_thread: [], open_daily: ['ctrl+3'] },
        bindings: { select_thread: [], go_to_tab: [], open_daily: ['mod+3'] },
        errors: [],
      },
    };
    const cmd3 = key({
      key: '3',
      code: 'Digit3',
      metaKey: true,
      ctrlKey: false,
      shiftKey: false,
      altKey: false,
    });
    const ctrl3 = key({
      key: '3',
      code: 'Digit3',
      metaKey: false,
      ctrlKey: true,
      shiftKey: false,
      altKey: false,
    });
    expect(chords(deferredNewDaemon, 'go_to_tab')).toEqual(['cmd+{n}']);
    expect(resolve(deferredNewDaemon, cmd3)).toEqual({ action: 'go_to_tab', n: 3 });
    expect(resolve(deferredNewDaemon, ctrl3)).toEqual({ action: 'open_daily', n: 0 });

    // Existing yielding actions (search_tabs, toggle_unread) stay present in wire chords so
    // older macOS chords-capable clients (whose fallback reads lossy config.keys) keep ⌘⇧A / ⌘U.
    const olderMacWithExistingYields = {
      ...defaultConfig,
      keys: { open_daily: 'mod+shift+a', open_plans: 'mod+u' },
      keybindings: {
        chords: {
          search_tabs: ['cmd+shift+a'],
          toggle_unread: ['cmd+u'],
          open_daily: ['ctrl+shift+a'],
          open_plans: ['ctrl+u'],
        },
        bindings: {},
        errors: [],
      },
    };
    expect(chords(olderMacWithExistingYields, 'search_tabs')).toEqual(['cmd+shift+a']);
    expect(chords(olderMacWithExistingYields, 'toggle_unread')).toEqual(['cmd+u']);
  });

  it('resolves and records macOS Option+digit chords via physical Digit code', () => {
    vi.stubGlobal('navigator', { platform: 'MacIntel' });
    const optDigit1 = key({
      key: '¡',
      code: 'Digit1',
      metaKey: true,
      ctrlKey: false,
      shiftKey: false,
      altKey: true,
    });
    expect(recordedChord(optDigit1, 'select_thread')).toBe('cmd+alt+{n}');
    const custom = {
      ...defaultConfig,
      keybindings: {
        chords: { select_thread: ['cmd+alt+{n}'], go_to_tab: ['cmd+{n}'] },
        bindings: {},
        errors: [],
      },
    };
    expect(resolve(custom, optDigit1)).toEqual({ action: 'select_thread', n: 1 });
  });

  it('detects visible open dialogs while ignoring closed popovers and hidden elements', () => {
    const root = document.createElement('div');
    document.body.append(root);
    try {
      expect(hasOpenDialog()).toBe(false);

      // Permanently mounted closed PR/status popover (`popover="auto" role="dialog"`).
      const trigger = document.createElement('button');
      trigger.setAttribute('popovertarget', 'pr-pop');
      trigger.setAttribute('aria-expanded', 'false');
      const popover = document.createElement('div');
      popover.id = 'pr-pop';
      popover.setAttribute('popover', 'auto');
      popover.setAttribute('role', 'dialog');
      root.append(trigger, popover);
      expect(hasOpenDialog()).toBe(false);

      // Opening the popover makes it an active dialog.
      trigger.setAttribute('aria-expanded', 'true');
      expect(hasOpenDialog()).toBe(true);
      trigger.setAttribute('aria-expanded', 'false');
      expect(hasOpenDialog()).toBe(false);

      // Hidden dialogs and dialogs inside display:none containers are ignored.
      const hiddenDialog = document.createElement('div');
      hiddenDialog.setAttribute('role', 'dialog');
      hiddenDialog.hidden = true;
      const hiddenParent = document.createElement('div');
      hiddenParent.style.display = 'none';
      const nestedDialog = document.createElement('div');
      nestedDialog.setAttribute('role', 'dialog');
      hiddenParent.append(nestedDialog);
      root.append(hiddenDialog, hiddenParent);
      expect(hasOpenDialog()).toBe(false);

      // A visible modal dialog is detected.
      const modal = document.createElement('div');
      modal.setAttribute('role', 'dialog');
      root.append(modal);
      expect(hasOpenDialog()).toBe(true);
    } finally {
      root.remove();
    }
  });
});
