// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { QuestionCard } from '../src/QuestionCard';
import { Settings } from '../src/Settings';
import { ThreadChat } from '../src/ThreadChat';
import { act as appAction, backend } from '../src/api';
import { ThreadDirectory } from '../src/hooks';
import { KeyConfig, resolve } from '../src/keys';
import {
  SEND_MESSAGE_STORAGE_KEY,
  effectiveSendKeyLabel,
  hasLineBreak,
  parseSendMessageMode,
  resolveMessageKey,
  sendMessageMode,
  sendMessageOptions,
  type SendMessageMode,
} from '../src/sendMessage';
import { createTranscriptCache } from '../src/transcripts';
import {
  defaultConfig,
  type Config,
  type Item,
  type QueuedMessage,
  type Thread,
} from '../src/types';
import type { Updates } from '../src/UpdateControls';

const { workflow } = vi.hoisted(() => ({ workflow: vi.fn() }));
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (command: string, args?: Record<string, unknown>) => {
    if (command === 'compose_answer') {
      const answer = args?.answer as { threadId: string; question: string; answers: unknown };
      return workflow(answer.threadId, 'answer_question', {
        id: answer.question,
        answers: answer.answers,
      });
    }
    if (command === 'list_workspace_files') return [];
    if (command === 'vendor_sign_ins') return ['openai'];
    return null;
  }),
}));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/WorkingFolder', () => ({ WorkingFolder: () => null }));
vi.mock('../src/EditorFontSetting', () => ({ EditorFontSetting: () => null }));
vi.mock('../src/WorktreeSettings', () => ({ WorktreeSettings: () => null }));
vi.mock('../src/PhoneSettings', () => ({ PhoneSettings: () => null }));
vi.mock('../src/HostsSettings', () => ({ HostsSettings: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  isLinkError: () => false,
  backend: vi.fn(async () => ({
    docs: [],
    models: [],
    errors: [],
    sounds: [],
    skills: [{ name: 'review', path: '/skills/review', description: 'Review changes' }],
    invalidSkills: [],
  })),
}));

const updates: Updates = {
  status: null,
  open: false,
  setOpen: vi.fn(),
  dismiss: vi.fn(),
  saving: false,
  phase: 'idle',
  progress: null,
  busy: false,
  changingChannel: false,
  checking: false,
  checked: false,
  error: '',
  check: vi.fn(),
  setChannel: vi.fn(),
  install: vi.fn(),
  checksEnded: 0,
  failure: { shown: null, dismiss: vi.fn() },
  goingBack: null,
  goBack: vi.fn(),
  cancelGoBack: vi.fn(),
  restart: {
    sequence: null,
    failure: null,
    start: vi.fn(),
    cancel: vi.fn(),
    clearFailure: vi.fn(),
  },
};

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
    clear: () => storage.clear(),
  });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal('matchMedia', () => ({
    matches: true,
    addEventListener() {},
    removeEventListener() {},
  }));
  sendMessageMode.set('enter');
  workflow.mockReset().mockResolvedValue(null);
  fail.mockReset();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function makeThread(status: Thread['status'] = 'idle'): Thread {
  return {
    id: crypto.randomUUID(),
    title: 'Composer test',
    cwd: '/tmp',
    model: '',
    effort: '',
    window: 0,
    contextWindow: null,
    instructions: '',
    placement: 'active',
    hold: '',
    position: 0,
    draft: '',
    document: '',
    scroll: 0,
    status,
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
  };
}

async function mountChat({
  status = 'idle',
  sendAfterTurn = false,
  queued = [],
  directory = [],
  config = {},
}: {
  status?: Thread['status'];
  sendAfterTurn?: boolean;
  queued?: QueuedMessage[];
  directory?: { id: string; title: string; placement: 'active' | 'backlog' | 'retired' }[];
  config?: Partial<Config>;
} = {}) {
  const thread = makeThread(status);
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [],
    before: null,
  }));
  await transcripts.ensure(thread.id);
  const mergedConfig: Config = {
    ...defaultConfig,
    ...config,
    sendAfterTurn: { enabled: sendAfterTurn },
  };
  await act(async () =>
    root.render(
      <KeyConfig value={mergedConfig}>
        <ThreadDirectory value={directory}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={queued.map((message) => ({ ...message, threadId: thread.id }))}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={fail}
            config={mergedConfig}
            openPalette={vi.fn()}
          />
        </ThreadDirectory>
      </KeyConfig>,
    ),
  );
  return { thread };
}

const composerInput = () =>
  container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;

async function typeInto(element: HTMLTextAreaElement, value: string, caret = value.length) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      element,
      value,
    );
    element.setSelectionRange(caret, caret);
    element.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function pressKey(
  element: Element,
  key: string,
  init: KeyboardEventInit & { keyCode?: number } = {},
) {
  const { keyCode, ...rest } = init;
  const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...rest });
  if (keyCode !== undefined) {
    Object.defineProperty(event, 'keyCode', { value: keyCode });
  }
  await act(async () => {
    element.dispatchEvent(event);
  });
  return event;
}

const sentMessages = () =>
  vi
    .mocked(invoke)
    .mock.calls.filter(([command]) => command === 'compose_send')
    .map(([, args]) => (args as { message: { prompt: string; delivery: string } }).message);

describe('sendMessage pure helpers', () => {
  it('parses stored modes safely with enter as default', () => {
    expect(parseSendMessageMode(null)).toBe('enter');
    expect(parseSendMessageMode('')).toBe('enter');
    expect(parseSendMessageMode('enter')).toBe('enter');
    expect(parseSendMessageMode('multiline')).toBe('multiline');
    expect(parseSendMessageMode('mod_enter')).toBe('mod_enter');
    expect(parseSendMessageMode('unknown')).toBe('enter');
  });

  it('builds platform-aware option labels for macOS and Linux/Windows', () => {
    expect(sendMessageOptions(true)).toEqual([
      { value: 'enter', label: 'Enter' },
      { value: 'multiline', label: '⌘ + Enter for multiline prompts' },
      { value: 'mod_enter', label: '⌘ + Enter always' },
    ]);
    expect(sendMessageOptions(false)).toEqual([
      { value: 'enter', label: 'Enter' },
      { value: 'multiline', label: 'Ctrl + Enter for multiline prompts' },
      { value: 'mod_enter', label: 'Ctrl + Enter always' },
    ]);
  });

  it('detects explicit line breaks only', () => {
    expect(hasLineBreak('')).toBe(false);
    expect(hasLineBreak('a very long single-line prompt without any break')).toBe(false);
    expect(hasLineBreak('line 1\nline 2')).toBe(true);
    expect(hasLineBreak('line 1\n')).toBe(true);
    expect(hasLineBreak('line 1\r\nline 2')).toBe(true);
  });

  it('enforces platform modifier separation on macOS vs Linux and Windows', () => {
    const macCtrlEnter = new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true });
    const macCmdEnter = new KeyboardEvent('keydown', { key: 'Enter', metaKey: true });
    vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
    expect(resolveMessageKey(defaultConfig, 'mod_enter', 'hello', macCtrlEnter)).toBeNull();
    expect(resolveMessageKey(defaultConfig, 'mod_enter', 'hello', macCmdEnter)).toBe('send');
    expect(effectiveSendKeyLabel(defaultConfig, 'mod_enter', 'hello')).toBe('⌘↵');
    expect(effectiveSendKeyLabel(defaultConfig, 'multiline', 'hello')).toBe('↵');
    expect(effectiveSendKeyLabel(defaultConfig, 'multiline', 'hello\nworld')).toBe('⌘↵');

    for (const platform of ['Linux x86_64', 'Win32']) {
      vi.spyOn(navigator, 'platform', 'get').mockReturnValue(platform);
      expect(resolveMessageKey(defaultConfig, 'mod_enter', 'hello', macCtrlEnter)).toBe('send');
      expect(effectiveSendKeyLabel(defaultConfig, 'mod_enter', 'hello')).toBe('Ctrl+↵');
      expect(effectiveSendKeyLabel(defaultConfig, 'multiline', 'hello')).toBe('↵');
      expect(effectiveSendKeyLabel(defaultConfig, 'multiline', 'hello\nworld')).toBe('Ctrl+↵');
    }
  });

  it('preserves custom keybindings.toml chords in enter mode and non-Enter chords in all modes', () => {
    const custom: Config = {
      ...defaultConfig,
      keybindings: {
        chords: { send: ['alt+enter'], newline: ['enter'] },
        bindings: { send: ['alt+enter'], newline: ['enter'] },
        errors: [],
      },
    };
    const plainEnter = new KeyboardEvent('keydown', { key: 'Enter' });
    const altEnter = new KeyboardEvent('keydown', { key: 'Enter', altKey: true });
    expect(resolveMessageKey(custom, 'enter', 'hello', plainEnter)).toBe('newline');
    expect(resolveMessageKey(custom, 'enter', 'hello', altEnter)).toBe('send');
    expect(resolveMessageKey(custom, 'mod_enter', 'hello', altEnter)).toBe('send');
  });

  it('excludes enabled send_after_turn chords from effectiveSendKeyLabel in non-default modes', () => {
    const withFallback: Config = {
      ...defaultConfig,
      sendAfterTurn: { enabled: true },
      keybindings: {
        chords: { send: ['alt+enter'], send_after_turn: ['cmd+enter'] },
        bindings: { send: ['alt+enter'], send_after_turn: ['mod+enter'] },
        errors: [],
      },
    };
    const withoutFallback: Config = {
      ...withFallback,
      keybindings: {
        chords: { send: [], send_after_turn: ['cmd+enter'] },
        bindings: { send: [], send_after_turn: ['mod+enter'] },
        errors: [],
      },
    };
    vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
    expect(effectiveSendKeyLabel(withFallback, 'mod_enter', 'hello')).toBe('⌥↵');
    expect(effectiveSendKeyLabel(withFallback, 'multiline', 'hello\nworld')).toBe('⌥↵');
    expect(effectiveSendKeyLabel(withFallback, 'multiline', 'hello')).toBe('↵');
    expect(effectiveSendKeyLabel(withoutFallback, 'mod_enter', 'hello')).toBe('');
    expect(effectiveSendKeyLabel(withoutFallback, 'multiline', 'hello\nworld')).toBe('');
    // Disabled sendAfterTurn does not exclude cmd+enter.
    expect(
      effectiveSendKeyLabel(
        { ...withFallback, sendAfterTurn: { enabled: false } },
        'mod_enter',
        'hello',
      ),
    ).toBe('⌘↵');

    vi.spyOn(navigator, 'platform', 'get').mockReturnValue('Linux x86_64');
    expect(effectiveSendKeyLabel(withFallback, 'mod_enter', 'hello')).toBe('Alt+↵');
    expect(effectiveSendKeyLabel(withFallback, 'multiline', 'hello\nworld')).toBe('Alt+↵');
    expect(effectiveSendKeyLabel(withoutFallback, 'mod_enter', 'hello')).toBe('');

    // Shifted-punctuation alias overlap (cmd+shift+/ vs cmd+shift+?) is also excluded.
    const shiftedOverlap: Config = {
      ...defaultConfig,
      sendAfterTurn: { enabled: true },
      keybindings: {
        chords: {
          cycle_favorite_model: [],
          send: ['cmd+shift+/'],
          send_after_turn: ['cmd+enter', 'cmd+shift+?'],
        },
        bindings: {
          cycle_favorite_model: [],
          send: ['mod+shift+/'],
          send_after_turn: ['mod+enter', 'mod+shift+?'],
        },
        errors: [],
      },
    };
    for (const platform of ['Linux x86_64', 'Win32', 'MacIntel']) {
      vi.spyOn(navigator, 'platform', 'get').mockReturnValue(platform);
      expect(effectiveSendKeyLabel(shiftedOverlap, 'mod_enter', 'hello')).toBe('');
      expect(effectiveSendKeyLabel(shiftedOverlap, 'multiline', 'hello\nworld')).toBe('');
      expect(effectiveSendKeyLabel(shiftedOverlap, 'multiline', 'hello')).toBe('↵');
    }
  });
});

describe('ThreadChat composer Send message modes', () => {
  it('Enter mode (default): Enter and Cmd+Enter send, Shift+Enter inserts newline, empty Enter prevented', async () => {
    await mountChat({ status: 'idle' });
    expect((await pressKey(composerInput(), 'Enter')).defaultPrevented).toBe(true);
    expect(sentMessages()).toEqual([]);

    await typeInto(composerInput(), 'single line');
    expect((await pressKey(composerInput(), 'Enter', { shiftKey: true })).defaultPrevented).toBe(
      false,
    );
    expect((await pressKey(composerInput(), 'Enter')).defaultPrevented).toBe(true);
    expect(sentMessages()).toMatchObject([{ prompt: 'single line', delivery: 'steer' }]);

    await typeInto(composerInput(), 'second prompt');
    expect((await pressKey(composerInput(), 'Enter', { metaKey: true })).defaultPrevented).toBe(
      true,
    );
    expect(sentMessages()).toHaveLength(2);
  });

  it('multiline mode: single-line Enter sends, multiline Enter inserts newline, deleting newlines restores Enter-to-send', async () => {
    sendMessageMode.set('multiline');
    await mountChat({ status: 'running', sendAfterTurn: true });
    const hintKeys = () =>
      [...container.querySelectorAll('.composer-hint kbd')].map((k) => k.textContent);

    // Single-line: Enter sends and hint shows ↵.
    await typeInto(composerInput(), 'quick check');
    expect(hintKeys()).toEqual(['↵', 'Tab']);
    expect((await pressKey(composerInput(), 'Enter')).defaultPrevented).toBe(true);
    expect(sentMessages()).toMatchObject([{ prompt: 'quick check', delivery: 'steer' }]);

    // Shift+Enter transitions to multiline (simulated by inserting \n as browser does natively).
    await typeInto(composerInput(), 'line one');
    expect((await pressKey(composerInput(), 'Enter', { shiftKey: true })).defaultPrevented).toBe(
      false,
    );
    await typeInto(composerInput(), 'line one\nline two');
    expect(hintKeys()).toEqual(['⌘↵', 'Tab']);

    // Multiline: Enter does NOT send (native newline allowed), Tab still queues, Cmd+Enter steers.
    expect((await pressKey(composerInput(), 'Enter')).defaultPrevented).toBe(false);
    expect(sentMessages()).toHaveLength(1);
    expect((await pressKey(composerInput(), 'Tab')).defaultPrevented).toBe(true);
    expect(sentMessages()).toHaveLength(2);
    expect(sentMessages()[1]).toMatchObject({ prompt: 'line one\nline two', delivery: 'queue' });

    // Pasted multiline text: Enter inserts newline, Cmd+Enter sends.
    await typeInto(composerInput(), 'pasted a\npasted b');
    expect((await pressKey(composerInput(), 'Enter')).defaultPrevented).toBe(false);
    expect((await pressKey(composerInput(), 'Enter', { metaKey: true })).defaultPrevented).toBe(
      true,
    );
    expect(sentMessages()).toHaveLength(3);
    expect(sentMessages()[2]).toMatchObject({ prompt: 'pasted a\npasted b', delivery: 'steer' });

    // Deleting newlines back to 1 line restores Enter-to-send and ↵ hint.
    await typeInto(composerInput(), 'back to one\nline');
    expect(hintKeys()).toEqual(['⌘↵', 'Tab']);
    await typeInto(composerInput(), 'back to one line');
    expect(hintKeys()).toEqual(['↵', 'Tab']);
    expect((await pressKey(composerInput(), 'Enter')).defaultPrevented).toBe(true);
    expect(sentMessages()).toHaveLength(4);
    expect(sentMessages()[3]).toMatchObject({ prompt: 'back to one line', delivery: 'steer' });
  });

  it('mod_enter mode: Enter always inserts newline, Cmd+Enter (Mac) / Ctrl+Enter (Linux) sends, Tab still queues', async () => {
    sendMessageMode.set('mod_enter');
    await mountChat({ status: 'running', sendAfterTurn: true });
    const hintKeys = () =>
      [...container.querySelectorAll('.composer-hint kbd')].map((k) => k.textContent);
    expect(hintKeys()).toEqual(['⌘↵', 'Tab']);

    // Empty box: plain Enter inserts newline natively, does not send.
    expect((await pressKey(composerInput(), 'Enter')).defaultPrevented).toBe(false);

    // Single-line box: plain Enter & Ctrl+Enter (Mac) do not send; Cmd+Enter steers.
    await typeInto(composerInput(), 'one line');
    expect((await pressKey(composerInput(), 'Enter')).defaultPrevented).toBe(false);
    expect((await pressKey(composerInput(), 'Enter', { ctrlKey: true })).defaultPrevented).toBe(
      false,
    );
    expect(sentMessages()).toEqual([]);
    expect((await pressKey(composerInput(), 'Enter', { metaKey: true })).defaultPrevented).toBe(
      true,
    );
    expect(sentMessages()).toMatchObject([{ prompt: 'one line', delivery: 'steer' }]);

    // Tab still queues while running.
    await typeInto(composerInput(), 'after turn');
    expect((await pressKey(composerInput(), 'Tab')).defaultPrevented).toBe(true);
    expect(sentMessages()[1]).toMatchObject({ prompt: 'after turn', delivery: 'queue' });

    // Linux/Windows: Ctrl+Enter sends and hint shows Ctrl+↵.
    vi.spyOn(navigator, 'platform', 'get').mockReturnValue('Linux x86_64');
    await act(async () => root.unmount());
    root = createRoot(container);
    await mountChat({ status: 'running', sendAfterTurn: true });
    expect([...container.querySelectorAll('.composer-hint kbd')].map((k) => k.textContent)).toEqual(
      ['Ctrl+↵', 'Tab'],
    );
    await typeInto(composerInput(), 'from linux');
    expect((await pressKey(composerInput(), 'Enter')).defaultPrevented).toBe(false);
    expect((await pressKey(composerInput(), 'Enter', { ctrlKey: true })).defaultPrevented).toBe(
      true,
    );
    expect(sentMessages().at(-1)).toMatchObject({ prompt: 'from linux', delivery: 'steer' });
  });

  it.each<SendMessageMode>(['enter', 'multiline', 'mod_enter'])(
    'guards IME composition, whitespace-only prompts, and slash/@-mention completion popups in %s mode',
    async (mode) => {
      sendMessageMode.set(mode);
      await mountChat({
        status: 'idle',
        directory: [{ id: 'release', title: 'Release notes', placement: 'active' }],
      });

      // Whitespace-only multiline draft never sends on Cmd+Enter.
      await typeInto(composerInput(), '   \n   ');
      expect((await pressKey(composerInput(), 'Enter', { metaKey: true })).defaultPrevented).toBe(
        true,
      );
      expect(sentMessages()).toEqual([]);

      // IME isComposing & WebKit keyCode 229 never send even with Cmd+Enter.
      await typeInto(composerInput(), '日本語');
      expect(
        (await pressKey(composerInput(), 'Enter', { isComposing: true })).defaultPrevented,
      ).toBe(false);
      expect(
        (await pressKey(composerInput(), 'Enter', { metaKey: true, keyCode: 229 }))
          .defaultPrevented,
      ).toBe(false);
      expect(sentMessages()).toEqual([]);

      // Slash completion popup: Enter accepts the completion, never sends.
      await typeInto(composerInput(), '/rev');
      expect(container.querySelector('.slash-completer')).not.toBeNull();
      expect((await pressKey(composerInput(), 'Enter')).defaultPrevented).toBe(true);
      expect(composerInput().value).toBe('/review ');
      expect(sentMessages()).toEqual([]);

      // @-mention completion popup: Enter accepts the mention, never sends.
      await typeInto(composerInput(), '@Rel');
      await act(async () => {});
      expect(container.querySelector('.slash-completer')).not.toBeNull();
      expect((await pressKey(composerInput(), 'Enter')).defaultPrevented).toBe(true);
      expect(composerInput().value).toContain('@Release notes');
      expect(sentMessages()).toEqual([]);
    },
  );

  it('stops propagation of mode-owned Cmd+Enter so an overlapping app shortcut does not also fire', async () => {
    const custom: Partial<Config> = {
      keybindings: {
        chords: { send: ['alt+enter'], command_palette: ['cmd+enter'] },
        bindings: { send: ['alt+enter'], command_palette: ['mod+enter'] },
        errors: [],
      },
    };
    const appHits: string[] = [];
    const onWindowKeyDown = (event: KeyboardEvent) => {
      const hit = resolve({ ...defaultConfig, ...custom }, event);
      if (hit) appHits.push(hit.action);
    };
    window.addEventListener('keydown', onWindowKeyDown);
    try {
      sendMessageMode.set('mod_enter');
      const queued: QueuedMessage = {
        id: crypto.randomUUID(),
        threadId: '',
        prompt: 'queued line',
        skills: [],
        attachments: [],
        state: 'queued',
      };
      await mountChat({ status: 'running', sendAfterTurn: true, queued: [queued], config: custom });

      await typeInto(composerInput(), 'send without opening palette');
      expect((await pressKey(composerInput(), 'Enter', { metaKey: true })).defaultPrevented).toBe(
        true,
      );
      expect(sentMessages()).toMatchObject([
        { prompt: 'send without opening palette', delivery: 'steer' },
      ]);
      expect(appHits).toEqual([]);

      // AfterTurnRow inline editor also isolates Cmd+Enter from window shortcuts.
      const editBtn = container.querySelector<HTMLButtonElement>(
        '[aria-label="Edit message sent after this turn"]',
      )!;
      await act(async () => editBtn.click());
      const editor = container.querySelector<HTMLTextAreaElement>(
        'textarea[aria-label="Message sent after this turn"]',
      )!;
      expect((await pressKey(editor, 'Enter', { metaKey: true })).defaultPrevented).toBe(true);
      expect(appHits).toEqual([]);
    } finally {
      window.removeEventListener('keydown', onWindowKeyDown);
    }
  });

  it('does not advertise a send_after_turn chord as the steer shortcut in .composer-hint', async () => {
    sendMessageMode.set('mod_enter');
    await mountChat({
      status: 'running',
      sendAfterTurn: true,
      config: {
        keybindings: {
          chords: { send: ['alt+enter'], send_after_turn: ['cmd+enter'] },
          bindings: { send: ['alt+enter'], send_after_turn: ['mod+enter'] },
          errors: [],
        },
      },
    });
    expect([...container.querySelectorAll('.composer-hint kbd')].map((k) => k.textContent)).toEqual(
      ['⌥↵', '⌘↵'],
    );
  });
});

describe('Secondary message textareas (AfterTurnRow & QuestionCard)', () => {
  it('AfterTurnRow inline queued-message editor honors multiline and mod_enter modes', async () => {
    const message: QueuedMessage = {
      id: crypto.randomUUID(),
      threadId: '',
      prompt: 'line 1\nline 2',
      skills: [],
      attachments: [],
      state: 'queued',
    };
    sendMessageMode.set('multiline');
    await mountChat({ status: 'running', sendAfterTurn: true, queued: [message] });

    const editBtn = () =>
      container.querySelector<HTMLButtonElement>(
        '[aria-label="Edit message sent after this turn"]',
      )!;
    const editor = () =>
      container.querySelector<HTMLTextAreaElement>(
        'textarea[aria-label="Message sent after this turn"]',
      );

    await act(async () => editBtn().click());
    expect(editor()?.value).toBe('line 1\nline 2');

    // Multiline queued edit in multiline mode: Enter inserts newline; Cmd+Enter saves.
    expect((await pressKey(editor()!, 'Enter')).defaultPrevented).toBe(false);
    expect(editor()).not.toBeNull();
    expect((await pressKey(editor()!, 'Enter', { metaKey: true })).defaultPrevented).toBe(true);
    expect(editor()).toBeNull();
    expect(appAction).toHaveBeenLastCalledWith(
      expect.objectContaining({ action: 'edit_queued', editing: false, prompt: 'line 1\nline 2' }),
    );

    // Single-line queued edit in multiline mode: Enter saves.
    await act(async () => editBtn().click());
    await typeInto(editor()!, 'single line edit');
    expect((await pressKey(editor()!, 'Enter')).defaultPrevented).toBe(true);
    expect(editor()).toBeNull();

    // Single-line queued edit in mod_enter mode: Enter does not save; Cmd+Enter saves.
    await act(async () => {
      sendMessageMode.set('mod_enter');
    });
    await act(async () => editBtn().click());
    await typeInto(editor()!, 'still editing');
    expect((await pressKey(editor()!, 'Enter')).defaultPrevented).toBe(false);
    expect(editor()).not.toBeNull();
    expect((await pressKey(editor()!, 'Enter', { metaKey: true })).defaultPrevented).toBe(true);
    expect(editor()).toBeNull();
    expect(appAction).toHaveBeenLastCalledWith(
      expect.objectContaining({ action: 'edit_queued', editing: false, prompt: 'still editing' }),
    );
  });

  it('QuestionCard free-text textarea honors Send message while option buttons still submit on Enter', async () => {
    const item: Item = {
      id: 'q1',
      threadId: 'thread',
      kind: 'question',
      state: 'pending',
      text: 'Pick one',
      request: {
        id: 'q1',
        question: true,
        questions: [
          { id: 'q1', question: 'Pick one', multiple: false, options: ['Alpha', 'Beta'] },
        ],
      },
    };
    sendMessageMode.set('mod_enter');
    await act(async () =>
      root.render(
        <KeyConfig value={defaultConfig}>
          <QuestionCard item={item} fail={fail} autoFocus />
        </KeyConfig>,
      ),
    );
    expect(container.querySelector('.question-key-hint')?.textContent).toBe(
      '⌘↵ to send · ↵ for a new line',
    );
    const textarea = () =>
      container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Your answer"]')!;
    await typeInto(textarea(), 'first line');
    // Plain Enter inside textarea does not submit.
    expect((await pressKey(textarea(), 'Enter')).defaultPrevented).toBe(false);
    expect(workflow).not.toHaveBeenCalled();
    // Cmd+Enter inside textarea submits.
    await act(async () => {
      const event = new KeyboardEvent('keydown', {
        key: 'Enter',
        metaKey: true,
        bubbles: true,
        cancelable: true,
      });
      textarea().dispatchEvent(event);
      expect(event.defaultPrevented).toBe(true);
      await Promise.resolve();
    });
    expect(workflow).toHaveBeenCalledWith('thread', 'answer_question', {
      id: 'q1',
      answers: { q1: { selected: [], text: 'first line' } },
    });

    // Multiline mode: multiline textarea Enter inserts newline; Cmd+Enter submits.
    workflow.mockReset();
    await act(async () => root.unmount());
    sendMessageMode.set('multiline');
    root = createRoot(container);
    await act(async () =>
      root.render(
        <KeyConfig value={defaultConfig}>
          <QuestionCard item={item} fail={fail} autoFocus />
        </KeyConfig>,
      ),
    );
    expect(container.querySelector('.question-key-hint')?.textContent).toBe(
      '↵ / ⌘↵ to send · ⇧↵ for a new line',
    );
    await typeInto(textarea(), 'line 1\nline 2');
    expect((await pressKey(textarea(), 'Enter')).defaultPrevented).toBe(false);
    expect(workflow).not.toHaveBeenCalled();
    // Single-line textarea Enter submits.
    await typeInto(textarea(), 'one line');
    await act(async () => {
      textarea().dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
      );
      await Promise.resolve();
    });
    expect(workflow).toHaveBeenCalledWith('thread', 'answer_question', {
      id: 'q1',
      answers: { q1: { selected: [], text: 'one line' } },
    });

    // Pressing Enter while focused on an option button still submits in mod_enter mode.
    workflow.mockReset();
    await act(async () => root.unmount());
    sendMessageMode.set('mod_enter');
    root = createRoot(container);
    await act(async () =>
      root.render(
        <KeyConfig value={defaultConfig}>
          <QuestionCard item={item} fail={fail} autoFocus />
        </KeyConfig>,
      ),
    );
    const option = container.querySelector<HTMLButtonElement>('.question-option')!;
    await act(async () => option.click());
    await act(async () => {
      option.focus();
      option.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
      );
      await Promise.resolve();
    });
    expect(workflow).toHaveBeenCalledWith('thread', 'answer_question', {
      id: 'q1',
      answers: { q1: { selected: ['Alpha'], text: '' } },
    });
  });
});

describe('Settings → Agent → Messages UI & search', () => {
  async function mountSettings(config: Config = defaultConfig) {
    vi.mocked(backend).mockResolvedValue({ models: [], errors: [], sounds: [] });
    await act(async () =>
      root.render(
        <Settings
          config={config}
          configPath="/fixture/config.toml"
          updates={updates}
          chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
          section={{ page: 'agent', group: 'Messages' }}
          close={vi.fn()}
          fail={fail}
        />,
      ),
    );
  }

  it('renders Send message with exact copy, persists selection, and stays visible without sendAfterTurn', async () => {
    await mountSettings({ ...defaultConfig, sendAfterTurn: undefined });
    const select = container.querySelector<HTMLSelectElement>('select[aria-label="Send message"]')!;
    expect(select).not.toBeNull();
    expect(select.value).toBe('enter');
    expect(container.textContent).toContain('Send message');
    expect(container.textContent).toContain(
      'Choose when Enter sends a prompt or inserts a new line',
    );
    expect([...select.options].map((option) => option.textContent)).toEqual([
      'Enter',
      '⌘ + Enter for multiline prompts',
      '⌘ + Enter always',
    ]);

    await act(async () => {
      select.value = 'multiline';
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
    expect(sendMessageMode.get()).toBe('multiline');
    expect(localStorage.getItem(SEND_MESSAGE_STORAGE_KEY)).toBe('multiline');
    expect(appAction).not.toHaveBeenCalled();

    // Linux/Windows labels use Ctrl + Enter.
    vi.spyOn(navigator, 'platform', 'get').mockReturnValue('Linux x86_64');
    await act(async () => root.unmount());
    root = createRoot(container);
    await mountSettings();
    const linuxSelect = container.querySelector<HTMLSelectElement>(
      'select[aria-label="Send message"]',
    )!;
    expect(linuxSelect.value).toBe('multiline');
    expect([...linuxSelect.options].map((option) => option.textContent)).toEqual([
      'Enter',
      'Ctrl + Enter for multiline prompts',
      'Ctrl + Enter always',
    ]);
  });

  it('is discoverable through Settings search', async () => {
    await mountSettings();
    const search = container.querySelector<HTMLInputElement>('.settings-search input')!;
    for (const query of ['send message', 'multiline', 'new line']) {
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
          search,
          query,
        );
        search.dispatchEvent(new Event('input', { bubbles: true }));
      });
      const select = container.querySelector<HTMLSelectElement>(
        'select[aria-label="Send message"]',
      )!;
      expect(select.closest('[data-search-hidden]'), query).toBeNull();
    }
  });
});
