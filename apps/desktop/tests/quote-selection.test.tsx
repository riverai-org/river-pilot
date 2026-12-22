// @vitest-environment jsdom
import { invoke } from '@tauri-apps/api/core';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { composerDraft } from '../src/composerDrafts';
import { KeyConfig } from '../src/keys';
import { quoteInMessage, quoteText } from '../src/QuoteSelection';
import { ThreadChat } from '../src/ThreadChat';
import { mentionToken } from '../src/threadMentions';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type Item, type Thread } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));

const VIEW = { left: 0, top: 0, right: 800, bottom: 600, width: 800, height: 600, x: 0, y: 0 };
const SELECTED = {
  left: 100,
  top: 50,
  right: 180,
  bottom: 66,
  width: 80,
  height: 16,
  x: 100,
  y: 50,
};

const link = mentionToken({ id: 'af83e517-0737-4b48-a262-db362b274804', title: 'Chief of Staff' });

let container: HTMLDivElement;
let root: Root;
let selected = SELECTED;
let observers: { notify: ResizeObserverCallback; targets: Element[] }[] = [];
const fail = vi.fn();
const valueSetter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;

/** Inserts `text` at the caret the way the browser's insertText edit does. */
function insertText(input: HTMLTextAreaElement, text: string) {
  const { selectionStart: start, selectionEnd: end, value } = input;
  const init = { bubbles: true, inputType: 'insertText', data: text };
  input.dispatchEvent(new InputEvent('beforeinput', { ...init, cancelable: true }));
  valueSetter.call(input, value.slice(0, start) + text + value.slice(end));
  input.setSelectionRange(start + text.length, start + text.length);
  input.dispatchEvent(new InputEvent('input', init));
}

async function press(input: HTMLTextAreaElement, init: KeyboardEventInit) {
  await act(async () => {
    input.dispatchEvent(
      new KeyboardEvent('keydown', { bubbles: true, cancelable: true, key: 'z', ...init }),
    );
  });
}

function thread(id: string, draft: string): Thread {
  return {
    id,
    title: 'Thread',
    cwd: '/tmp',
    model: '',
    effort: '',
    window: 0,
    contextWindow: null,
    instructions: '',
    placement: 'active',
    hold: '',
    position: 0,
    draft,
    document: '',
    scroll: 0,
    status: 'idle',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
  };
}

async function mount(id: string, draft: string, config = defaultConfig, more: Item[] = []) {
  const subject = thread(id, draft);
  const reply: Item = {
    id: 'reply',
    threadId: id,
    kind: 'user',
    state: 'complete',
    text: 'The fix ships today.',
  };
  const transcripts = createTranscriptCache(async () => ({
    threadId: id,
    items: [reply, ...more],
    before: null,
  }));
  await act(async () =>
    root.render(
      <KeyConfig value={config}>
        <ThreadChat
          thread={subject}
          transcripts={transcripts}
          controlItems={[]}
          queued={[]}
          detailsError=""
          save={vi.fn(async () => subject)}
          fail={fail}
          config={config}
          openPalette={vi.fn()}
        />
      </KeyConfig>,
    ),
  );
  return container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
}

const nextFrame = () => act(() => new Promise<void>((done) => requestAnimationFrame(() => done())));

/** Selects `phrase` in the first text node holding it, as the browser would. */
async function select(phrase: string, within: ParentNode = container) {
  const walker = document.createTreeWalker(within, NodeFilter.SHOW_TEXT);
  let node = walker.nextNode() as Text | null;
  while (node && !node.data.includes(phrase)) node = walker.nextNode() as Text | null;
  if (!node) throw new Error(`No text holds ${phrase}`);
  const start = node.data.indexOf(phrase);
  const range = document.createRange();
  range.setStart(node, start);
  range.setEnd(node, start + phrase.length);
  const selection = document.getSelection()!;
  selection.removeAllRanges();
  selection.addRange(range);
  document.dispatchEvent(new Event('selectionchange'));
  await nextFrame();
}

const quoteButton = () =>
  container.querySelector<HTMLButtonElement>('button[aria-label="Quote in message"]');

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  observers = [];
  vi.stubGlobal(
    'ResizeObserver',
    class {
      targets: Element[] = [];
      constructor(notify: ResizeObserverCallback) {
        observers.push({ notify, targets: this.targets });
      }
      observe(target: Element) {
        this.targets.push(target);
      }
      disconnect() {}
    },
  );
  // jsdom has no editing commands; this one edits the focused box like a browser.
  Object.defineProperty(document, 'execCommand', {
    configurable: true,
    value: (...[command, , text = '']: Parameters<Document['execCommand']>) => {
      const input = document.activeElement;
      if (command !== 'insertText' || !(input instanceof HTMLTextAreaElement)) return false;
      insertText(input, text);
      return true;
    },
  });
  vi.stubGlobal('matchMedia', () => ({
    matches: true,
    addEventListener() {},
    removeEventListener() {},
  }));
  // jsdom lays nothing out: the transcript fills the view and every selected
  // character sits on one line.
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue(VIEW as DOMRect);
  selected = SELECTED;
  Range.prototype.getBoundingClientRect = () => selected as DOMRect;
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  document.getSelection()?.removeAllRanges();
  delete (Range.prototype as Partial<Range>).getBoundingClientRect;
  delete (document as Partial<Document>).execCommand;
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('quotes selected transcript text into the composer on a new line', async () => {
  const input = await mount('quote', 'Thanks.');
  expect(quoteButton()).toBeNull();
  await select('fix ships today');
  const button = quoteButton()!;
  // Above the start of the selection, centred on it.
  expect(button.style.top).toBe(`${SELECTED.top - 6 - 28}px`);
  expect(button.style.left).toBe(`${SELECTED.left - 14}px`);
  const down = new MouseEvent('mousedown', { bubbles: true, cancelable: true });
  button.dispatchEvent(down);
  expect(down.defaultPrevented).toBe(true);
  await act(async () => button.click());
  expect(input.value).toBe('Thanks.\n> fix ships today\n\n');
  expect(document.activeElement).toBe(input);
  expect(input.selectionStart).toBe(input.value.length);
  expect(document.getSelection()?.isCollapsed ?? true).toBe(true);
  expect(quoteButton()).toBeNull();
  expect(fail).not.toHaveBeenCalled();
});

/** Presses a chord on whatever has focus; whether something took it. */
async function chord(init: KeyboardEventInit) {
  const event = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init });
  await act(async () => {
    (document.activeElement ?? document.body).dispatchEvent(event);
  });
  return event.defaultPrevented;
}

it('quotes the selection on its shortcut and lets the chord pass without one', async () => {
  vi.mocked(invoke).mockClear();
  const input = await mount('shortcut', 'Thanks.');
  expect(await chord({ key: 'e', metaKey: true })).toBe(false);
  expect(input.value).toBe('Thanks.');

  const outside = document.createElement('p');
  outside.textContent = 'Elsewhere on the page';
  document.body.append(outside);
  await select('Elsewhere', outside);
  expect(await chord({ key: 'e', ctrlKey: true })).toBe(false);
  expect(input.value).toBe('Thanks.');
  outside.remove();

  await select('fix ships today');
  expect(await chord({ key: 'e', ctrlKey: true })).toBe(true);
  expect(input.value).toBe('Thanks.\n> fix ships today\n\n');
  expect(document.activeElement).toBe(input);
  expect(input.selectionStart).toBe(input.value.length);
  expect(document.getSelection()?.isCollapsed ?? true).toBe(true);
  expect(quoteButton()).toBeNull();
  expect(fail).not.toHaveBeenCalled();
  // Counted for usage analytics once, where it quoted; the chord that passed is not.
  const counted = vi
    .mocked(invoke)
    .mock.calls.filter(
      ([command, args]) =>
        command === 'usage_track' &&
        (args as { event: { event: string } }).event.event === 'command_run',
    );
  expect(counted.map(([, args]) => args)).toEqual([
    { event: { event: 'command_run', command: 'quote_selection', via: 'key' } },
  ]);
});

it('quotes on the rebound chord and leaves the old one alone', async () => {
  const config = {
    ...defaultConfig,
    keybindings: { bindings: { quote_selection: ['mod+shift+e'] }, errors: [] },
  };
  const input = await mount('rebound', '', config);
  await select('fix ships today');
  expect(await chord({ key: 'e', metaKey: true })).toBe(false);
  expect(input.value).toBe('');
  expect(await chord({ key: 'E', metaKey: true, shiftKey: true })).toBe(true);
  expect(input.value).toBe('> fix ships today\n\n');
});

it('offers no remembering from a message that is nobody’s words', async () => {
  const memory = {
    ...defaultConfig,
    memory: {
      enabled: true,
      defaults: { consume: true, capture: true },
      inference: { enabled: false },
    },
  };
  await mount('remember', '', memory, [
    {
      id: 'tool-1',
      threadId: 'remember',
      kind: 'tool',
      state: 'complete',
      text: 'ran the tests: 12 passed',
      tool: { name: 'bash', arguments: {}, output: 'ran the tests: 12 passed' },
    },
  ]);
  const line = container.querySelector('[data-item-id="tool-1"]')!;
  expect(line).not.toBeNull();
  const words = line
    .textContent!.trim()
    .split(/\s+/)
    .find((word) => word.length > 3)!;
  await select(words, line);
  expect(quoteButton()).not.toBeNull();
  expect(container.querySelector('button[aria-label="Remember this"]')).toBeNull();
});

it('offers no remembering from a prompt the host wrote, though it reads as yours', async () => {
  const memory = {
    ...defaultConfig,
    memory: {
      enabled: true,
      defaults: { consume: true, capture: true },
      inference: { enabled: false },
    },
  };
  await mount('remember', '', memory, [
    {
      id: 'tick',
      threadId: 'remember',
      kind: 'user',
      state: 'complete',
      text: 'Reminder: check the nightly run.',
      scheduled: true,
    },
  ]);
  // A prompt the host wrote folds into the span; the reader opens it to select from it.
  const span = container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
  await act(async () => {
    span.open = true;
    span.dispatchEvent(new Event('toggle'));
  });
  await select('check the nightly');
  expect(quoteButton()).not.toBeNull();
  expect(container.querySelector('button[aria-label="Remember this"]')).toBeNull();
});

it('offers no remembering for a selection that reaches into a second message', async () => {
  const memory = {
    ...defaultConfig,
    memory: {
      enabled: true,
      defaults: { consume: true, capture: true },
      inference: { enabled: false },
    },
  };
  await mount('remember', '', memory, [
    {
      id: 'answer',
      threadId: 'remember',
      kind: 'assistant',
      state: 'complete',
      text: 'Then the release note follows.',
    },
  ]);
  const walker = document.createTreeWalker(container, NodeFilter.SHOW_TEXT);
  const texts: Text[] = [];
  for (let node = walker.nextNode(); node; node = walker.nextNode()) texts.push(node as Text);
  const from = texts.find((text) => text.data.includes('ships today'))!;
  const to = texts.find((text) => text.data.includes('release note'))!;
  const range = document.createRange();
  range.setStart(from, from.data.indexOf('ships'));
  range.setEnd(to, to.data.indexOf('note') + 4);
  const selection = document.getSelection()!;
  selection.removeAllRanges();
  selection.addRange(range);
  await act(async () => {
    document.dispatchEvent(new Event('selectionchange'));
  });
  await nextFrame();
  expect(quoteButton()).not.toBeNull();
  expect(container.querySelector('button[aria-label="Remember this"]')).toBeNull();
});

it('makes the quote one undo step that keeps thread chips and earlier edits', async () => {
  const input = await mount('undo', `Ask ${link}`);
  await act(async () => {
    input.focus();
    input.setSelectionRange(input.value.length, input.value.length);
    insertText(input, ' now');
  });
  await select('fix ships today');
  await act(async () => quoteButton()!.click());
  const quoted = 'Ask @Chief of Staff now\n> fix ships today\n\n';
  expect(input.value).toBe(quoted);
  expect(composerDraft({ id: 'undo', draft: '' }).text).toBe(
    `Ask ${link} now\n> fix ships today\n\n`,
  );
  await act(async () => insertText(input, 'Agreed'));
  const steps = [quoted, 'Ask @Chief of Staff now', 'Ask @Chief of Staff'];
  for (const step of steps) {
    await press(input, { metaKey: true });
    expect(input.value).toBe(step);
    expect(container.querySelectorAll('.composer-mention')).toHaveLength(1);
  }
  await press(input, { metaKey: true, shiftKey: true });
  await press(input, { metaKey: true, shiftKey: true });
  expect(input.value).toBe(quoted);
  expect(composerDraft({ id: 'undo', draft: '' }).text).toContain(link);
});

it('follows the selection when the transcript reflows without scrolling', async () => {
  await mount('reflow', '');
  await select('fix ships');
  expect(quoteButton()!.style.top).toBe(`${SELECTED.top - 34}px`);
  selected = { ...SELECTED, top: SELECTED.top + 50, bottom: SELECTED.bottom + 50 };
  const transcript = container.querySelector('.messages')!;
  await act(async () => {
    for (const observer of observers)
      if (observer.targets.includes(transcript)) observer.notify([], {} as ResizeObserver);
  });
  await nextFrame();
  expect(quoteButton()!.style.top).toBe(`${SELECTED.top + 50 - 34}px`);
});

it('waits for a pointer selection to finish before offering the quote', async () => {
  await mount('drag', '');
  const message = container.querySelector('.messages')!;
  message.dispatchEvent(new Event('pointerdown', { bubbles: true }));
  await select('fix ships');
  expect(quoteButton()).toBeNull();
  window.dispatchEvent(new Event('pointerup'));
  await nextFrame();
  expect(quoteButton()).not.toBeNull();
});

it('offers no quote for text selected outside the transcript', async () => {
  await mount('outside', '');
  const outside = document.createElement('p');
  outside.textContent = 'Elsewhere on the page';
  document.body.append(outside);
  await select('Elsewhere', outside);
  expect(quoteButton()).toBeNull();
  outside.remove();
});

it('quotes text a document sends into the message box of its thread only', async () => {
  const input = await mount('document', 'Thanks.');
  await act(async () => quoteInMessage('another', 'Not for this thread'));
  expect(input.value).toBe('Thanks.');
  await act(async () => quoteInMessage('document', 'Move the retry\ninto the loop'));
  expect(input.value).toBe('Thanks.\n> Move the retry\n> into the loop\n\n');
  expect(document.activeElement).toBe(input);
  expect(input.selectionStart).toBe(input.value.length);
  expect(fail).not.toHaveBeenCalled();
});

it('quotes every selected line on a new line and keeps a reply out of the quote', () => {
  expect(quoteText('', 'one')).toBe('> one\n\n');
  expect(quoteText('Earlier', 'one')).toBe('\n> one\n\n');
  expect(quoteText('Earlier\n', '  first\r\n\n\n\nsecond  \n')).toBe('> first\n>\n> second\n\n');
  expect(quoteText('> one\n\n', 'two')).toBe('> two\n\n');
});

it('offers to remember the selection, with its message, only while memory is on', async () => {
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  await mount('remember', '');
  await select('fix ships today');
  expect(quoteButton()).not.toBeNull();
  expect(container.querySelector('button[aria-label="Remember this"]')).toBeNull();
  act(() => root.unmount());
  root = createRoot(container);
  await mount('remember', '', {
    ...defaultConfig,
    memory: {
      enabled: true,
      defaults: { consume: true, capture: true },
      inference: { enabled: false },
    },
  });
  await select('fix ships today');
  const remember = container.querySelector<HTMLButtonElement>(
    'button[aria-label="Remember this"]',
  )!;
  expect(remember).not.toBeNull();
  await act(async () => remember.click());
  const dialog = container.querySelector('dialog.remember-dialog')!;
  expect(dialog).not.toBeNull();
  expect(dialog.querySelector('textarea')!.value).toBe('fix ships today');
  await act(async () => dialog.querySelector('form')!.requestSubmit());
  const { act: backendAct } = await import('../src/api');
  expect(backendAct).toHaveBeenCalledWith({
    action: 'memory',
    op: {
      op: 'approve',
      request: expect.stringMatching(/^[0-9a-f-]{36}$/),
      sourceThread: 'remember',
      sourceItem: 'reply',
      text: 'fix ships today',
      scope: 'global',
      kind: 'rule',
    },
  });
  expect(fail).not.toHaveBeenCalled();
});
