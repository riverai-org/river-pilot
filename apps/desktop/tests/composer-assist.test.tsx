// @vitest-environment jsdom
import { act, type ComponentProps } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { ThreadChat } from '../src/ThreadChat';
import { PlanStrip } from '../src/PlanStrip';
import { composerDraft, flushDrafts, loadDrafts } from '../src/composerDrafts';
import {
  clearDraftSuggestionDebug,
  showInlineTabStatus,
  suggestionReply,
  suggestMyNextMessage,
  SUGGESTION_WAIT_MS,
} from '../src/draftSuggestion';
import { act as appAction, workflow } from '../src/api';
import { fitTextHeight, lastSentText, planProgress } from '../src/composerAssist';
import { fileSearch } from '../src/fileSearch';
import { ThreadDirectory } from '../src/hooks';
import { setHostsForTest } from '../src/hosts';
import { chipText, type MentionCandidate } from '../src/threadMentions';
import { createTranscriptCache } from '../src/transcripts';
import {
  defaultConfig,
  type Artifact,
  type Config,
  type Item,
  type PlanTask,
  type Thread,
} from '../src/types';

vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  workflow: vi.fn(async () => null),
  isLinkError: () => false,
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));

/** The file search worker, answering in the same task order a real one would. */
class SearchWorker {
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onerror: ((event: { message: string }) => void) | null = null;
  private search = fileSearch([]);
  postMessage(data: { paths?: string[]; query?: string }) {
    if (data.paths) this.search = fileSearch(data.paths);
    const { query } = data;
    if (query !== undefined)
      queueMicrotask(() => this.onmessage?.({ data: { query, results: this.search(query) } }));
  }
  terminate() {}
}

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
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
  vi.stubGlobal('Worker', SearchWorker);
  clearDraftSuggestionDebug();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

function makeThread(status: Thread['status']): Thread {
  return {
    id: crypto.randomUUID(),
    title: 'Tides',
    cwd: '/tmp/tides',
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

async function mount(
  status: Thread['status'],
  {
    items = [],
    before = null,
    config = {},
    directory = [],
    thread = makeThread(status),
    chat = {},
  }: {
    items?: Item[];
    before?: number | null;
    config?: Partial<Config>;
    directory?: MentionCandidate[];
    thread?: Thread;
    chat?: Partial<ComponentProps<typeof ThreadChat>>;
  } = {},
) {
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: items.map((item) => ({ ...item, threadId: thread.id })),
    before,
  }));
  await transcripts.ensure(thread.id);
  await act(async () =>
    root.render(
      <ThreadDirectory.Provider value={directory}>
        <ThreadChat
          key={thread.id}
          thread={{ ...thread, status }}
          transcripts={transcripts}
          controlItems={[]}
          queued={[]}
          detailsError=""
          save={vi.fn(async () => thread)}
          fail={fail}
          config={{ ...defaultConfig, ...config }}
          openPalette={vi.fn()}
          {...chat}
        />
      </ThreadDirectory.Provider>,
    ),
  );
  return thread;
}

const input = () => container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
const stopButton = () => container.querySelector<HTMLButtonElement>('button[aria-label="Stop"]');

async function type(value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      input(),
      value,
    );
    input().setSelectionRange(value.length, value.length);
    input().dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function press(key: string, options: KeyboardEventInit = {}) {
  const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...options });
  await act(async () => {
    input().dispatchEvent(event);
  });
  return event.defaultPrevented;
}

const sent = (text: string, more: Partial<Item> = {}): Item => ({
  id: crypto.randomUUID(),
  threadId: '',
  kind: 'user',
  state: 'complete',
  text,
  at: '2026-11-02T20:27:00.000Z',
  ...more,
});

it('shows Stop as pressed before the host answers, and sends the gentle stop', async () => {
  let answer!: () => void;
  vi.mocked(appAction).mockImplementationOnce(
    () => new Promise((resolve) => (answer = () => resolve({}))),
  );
  const thread = await mount('running');
  await act(async () => stopButton()!.click());
  expect(appAction).toHaveBeenCalledExactlyOnceWith({ action: 'stop', id: thread.id });
  expect(stopButton()?.disabled).toBe(true);
  expect(stopButton()?.getAttribute('aria-busy')).toBe('true');
  expect(container.querySelector('.composer-footer [role="status"]')).not.toBeNull();
  await act(async () => answer());
  expect(fail).not.toHaveBeenCalled();
});

it('offers Stop again and reports the error when the host refuses it', async () => {
  vi.mocked(appAction).mockImplementationOnce(async () => {
    throw new Error('owner offline');
  });
  await mount('running');
  await act(async () => stopButton()!.click());
  expect(stopButton()?.disabled).toBe(false);
  expect(fail).toHaveBeenCalledOnce();
});

it('explains the send keys only while a turn runs, and Tab only when it sends after the turn', async () => {
  const keys = () =>
    [...container.querySelectorAll('.composer-hint kbd')].map((k) => k.textContent);
  await mount('idle');
  // The line itself stays, empty, so the composer does not move when a turn starts.
  expect(container.querySelector('.composer-hint')?.textContent).toBe('');
  await act(async () => root.unmount());
  root = createRoot(container);
  await mount('running');
  expect(keys()).toEqual(['↵']);
  // Each part of the line explains a key; Stop is a button and says what it does itself.
  const parts = [...container.querySelectorAll('.composer-hint > *')];
  expect(parts.map((part) => part.querySelectorAll('kbd').length)).toEqual([1]);
  await act(async () => root.unmount());
  root = createRoot(container);
  await mount('running', {
    config: {
      sendAfterTurn: { enabled: true },
      keybindings: { bindings: { send_after_turn: ['mod+enter'], send: ['enter'] }, errors: [] },
    },
  });
  expect(keys()).toHaveLength(2);
  expect(keys()[1]).not.toBe('Tab');
});

it('recalls the last typed message with Up in an empty box, and leaves Up alone otherwise', async () => {
  await mount('idle', {
    items: [
      sent('first ask'),
      sent('second ask'),
      sent('', { message: { type: 'notice', notice: { kind: 'reminder', text: 'wake' } } }),
    ],
  });
  expect(await press('ArrowUp')).toBe(true);
  expect(input().value).toBe('second ask');
  await type('second ask, with the tests');
  expect(await press('ArrowUp')).toBe(false);
  expect(input().value).toBe('second ask, with the tests');
});

it('completes a workspace file after @ and inserts its path as inline code', async () => {
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'list_workspace_files'
      ? ['README.md', 'src/format.js', 'src/tides.js', 'test/format.test.js']
      : null,
  );
  await mount('idle');
  await type('match @form');
  // The list and the search both answer after the keystroke.
  await act(async () => {});
  await act(async () => {});
  expect(invoke).toHaveBeenCalledWith('list_workspace_files', { cwd: '/tmp/tides', known: '' });
  const options = [...container.querySelectorAll('[role="listbox"] [role="option"]')];
  expect(options.map((option) => option.textContent)).toEqual([
    'src/format.js',
    'test/format.test.js',
  ]);
  expect(await press('Enter')).toBe(true);
  expect(input().value).toBe('match `src/format.js` ');
  expect(container.querySelector('[role="listbox"]')).toBeNull();
});

it('lists threads before files after @, even when a file matches better', async () => {
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'list_workspace_files' ? ['src/format.js'] : null,
  );
  await mount('idle', {
    directory: [{ id: 'platform', title: 'Platform cleanup', placement: 'active' }],
  });
  await type('ask @form');
  await act(async () => {});
  await act(async () => {});
  const options = [...container.querySelectorAll('[role="listbox"] [role="option"] strong')];
  expect(options.map((option) => option.textContent)).toEqual([
    '@Platform cleanup',
    'src/format.js',
  ]);
  expect(await press('Enter')).toBe(true);
  expect(input().value).toBe('ask @Platform cleanup ');
  expect(container.querySelector('.composer-mention')?.getAttribute('data-thread-id')).toBe(
    'platform',
  );
});

const humanTurn = () => [
  sent('¿Por qué falla la prueba?', { seq: 1 }),
  sent('Aún no la he probado en main.', { kind: 'assistant', seq: 2, reply: true }),
];
it('considers final replies after human answers, skips, notify_user handoffs, and trailing completed tools', () => {
  const [initial, final] = humanTurn();
  const skipped = {
    id: 'choice',
    question: 'Which option?',
    answer: { skipped: true, selected: [], text: '' },
  };
  const selected = {
    ...skipped,
    answer: { skipped: false, selected: ['option'], text: '' },
  };
  const freeText = {
    ...skipped,
    answer: { skipped: false, selected: [], text: 'custom answer' },
  };
  const continuation = (message: Extract<NonNullable<Item['message']>, { type: 'answer' }>) =>
    suggestionReply([initial, sent('', { seq: 3, message }), { ...final, seq: 4 }], false)?.seq;
  const human = {
    type: 'answer',
    via: 'needs_you',
    question: 'decision',
    questions: [skipped],
  } as const;
  const answer = { ...human, questions: [skipped] };
  expect(continuation(answer)).toBe(4);
  expect(continuation({ ...answer, questions: [selected] })).toBe(4);
  expect(continuation({ ...answer, questions: [freeText] })).toBe(4);
  expect(continuation({ ...answer, questions: [skipped, selected] })).toBe(4);
  expect(continuation({ ...answer, from: 'other-thread' })).toBeUndefined();
  expect(continuation({ ...answer, questions: [] })).toBeUndefined();
  expect(
    continuation({
      ...answer,
      questions: [{ ...skipped, answer: { skipped: false, selected: [], text: '' } }],
    }),
  ).toBeUndefined();
  expect(
    continuation({
      ...answer,
      questions: [{ ...skipped, answer: { skipped: true, selected: ['option'], text: '' } }],
    }),
  ).toBeUndefined();

  // notify_user handoff (no duplicate final reply) and trailing completed tool/reasoning items.
  const notified = sent('PR #42 is ready.', {
    kind: 'assistant',
    seq: 5,
    notification: true,
    reply: false,
  });
  const doneTool = sent('recorded', { kind: 'tool', seq: 6, state: 'complete' });
  const runningTool = sent('running', { kind: 'tool', seq: 7, state: 'running' });
  const emptyAssistant = sent('', {
    kind: 'assistant',
    seq: 8,
    state: 'complete',
    reply: false,
    notification: false,
  });
  const interrupted = sent('Interrupted ~15s ago. Resume unfinished work.', {
    seq: 9,
    interruptedAt: '2026-12-02T12:28:14.587Z',
    message: {
      type: 'notice',
      notice: { kind: 'interrupted', since: '2026-12-02T12:28:14.587Z' },
    },
  });
  expect(suggestionReply([initial, notified], false)?.seq).toBe(5);
  expect(suggestionReply([initial, final, doneTool], false)?.seq).toBe(2);
  expect(suggestionReply([initial, notified, doneTool], false)?.seq).toBe(5);
  expect(suggestionReply([initial, final, emptyAssistant], false)?.seq).toBe(2);
  expect(suggestionReply([initial, notified, emptyAssistant], false)?.seq).toBe(5);
  expect(suggestionReply([initial, final, runningTool], false)).toBeUndefined();

  // Resumed human turns walk past interrupted notices to the original prompt (or off-page prompt).
  expect(suggestionReply([initial, interrupted, { ...final, seq: 10 }], false)?.seq).toBe(10);
  expect(suggestionReply([interrupted, { ...final, seq: 10 }], true)?.seq).toBe(10);
  expect(suggestionReply([interrupted, { ...final, seq: 10 }], false)).toBeUndefined();
  expect(
    suggestionReply([sent('Tick', { scheduled: true }), interrupted, { ...final, seq: 10 }], false),
  ).toBeUndefined();

  // Background work waiting: completed reply after an earlier running tool, or notify_user before a running tool.
  const earlierRunningTool = sent('swift repro', { kind: 'tool', seq: 2, state: 'running' });
  const heldReply = sent('Found the root cause. Want me to implement it?', {
    kind: 'assistant',
    seq: 3,
    reply: false,
  });
  expect(suggestionReply([initial, earlierRunningTool, heldReply], false, true)?.seq).toBe(3);
  expect(suggestionReply([initial, earlierRunningTool, heldReply], false, false)).toBeUndefined();
  expect(suggestionReply([initial, notified, runningTool], false, true)?.seq).toBe(5);
  // Plain pre-tool narration before a running tool still never qualifies.
  expect(suggestionReply([initial, heldReply, runningTool], false, true)).toBeUndefined();
});

const insertButton = () =>
  container.querySelector<HTMLButtonElement>('button[aria-label="Insert suggestion"]');
const requests = () =>
  vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === 'suggest_next_message');
const followUp = 'Comprueba si también falla en main.';
function model(result: string | Promise<string | null> | null) {
  suggestMyNextMessage.set('on');
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'suggest_next_message' ? await result : null,
  );
}

it('keeps a preview out of saved drafts and sends; Tab inserts exactly one undoable edit', async () => {
  {
    model(followUp);
    const items = humanTurn();
    // The daemon retains the settled request ID on an idle thread.
    const thread = await mount('idle', {
      thread: { ...makeThread('idle'), requestId: items[0].id },
      items,
      config: { sendAfterTurn: { enabled: true } },
    });
    expect(requests()).toEqual([['suggest_next_message', { threadId: thread.id, replySeq: 2 }]]);
    const button = insertButton()!;
    expect(document.getElementById(button.getAttribute('aria-describedby')!)?.textContent).toBe(
      followUp,
    );
    expect(button.closest('[aria-live], [role="status"]')).toBeNull();
    expect(input().value).toBe('');
    expect(container.querySelector<HTMLButtonElement>('button[aria-label="Send"]')?.disabled).toBe(
      true,
    );
    await press('Enter');
    await flushDrafts(thread.id);
    expect(composerDraft(thread).text).toBe('');
    expect(invoke).not.toHaveBeenCalledWith('compose_save_draft', expect.anything());
    expect(await press('Tab', { shiftKey: true })).toBe(false);
    expect(await press('Tab', { isComposing: true })).toBe(false);
    expect(await press('Tab', { keyCode: 229 })).toBe(false);
    expect(input().value).toBe('');
    expect(await press('Tab')).toBe(true);
    expect(await press('Tab', { repeat: true })).toBe(true);
    expect(insertButton()).toBeNull();
    expect(input().value).toBe(followUp);
    expect(input().selectionStart).toBe(followUp.length);
    expect(input().selectionEnd).toBe(followUp.length);
    expect(composerDraft(thread).text).toBe(followUp);
    await flushDrafts(thread.id);
    expect(invoke).toHaveBeenCalledWith('compose_save_draft', {
      draft: expect.objectContaining({ text: followUp, threadId: thread.id }),
    });
    // Undo and a second Tab must work even if the host can no longer answer.
    vi.mocked(invoke).mockImplementation(async (command) =>
      command === 'suggest_next_message' ? new Promise(() => {}) : null,
    );
    expect(await press('z', { metaKey: true })).toBe(true);
    expect(input().value).toBe('');
    expect(insertButton()).not.toBeNull();
    expect(await press('Tab')).toBe(true);
    expect(input().value).toBe(followUp);
    expect(invoke).not.toHaveBeenCalledWith('compose_send', expect.anything());
    expect(appAction).not.toHaveBeenCalled();
    expect(requests()).toHaveLength(1);
  }
});

it.each(['{"question":"How many trials?"}', 'How many trials?', '比較しますか？'])(
  'never paints or inserts a non-prompt from an older host: %s',
  async (result) => {
    model(result);
    await mount('idle', { items: humanTurn() });
    expect(requests()).toHaveLength(1);
    expect(insertButton()).toBeNull();
    expect(await press('Tab')).toBe(false);
    expect(input().value).toBe('');
  },
);

it('inserts from the accessible button without intercepting Tab outside the editor', async () => {
  model(followUp);
  await mount('idle', { items: humanTurn() });
  const button = insertButton()!;
  await act(async () => button.focus());
  expect(
    button.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Tab', cancelable: true, bubbles: true }),
    ),
  ).toBe(true);
  expect(input().value).toBe('');
  await act(async () => button.click());
  expect(document.activeElement).toBe(input());
  expect(input().value).toBe(followUp);
  await type('');
  expect(input().value).toBe('');
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);
  expect(await press('z', { ctrlKey: true })).toBe(true);
  expect(await press('Escape')).toBe(false);
  expect(insertButton()).not.toBeNull();
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);
});

it('does not disable or dismiss the suggestion on Escape across refocus and revisiting', async () => {
  model(followUp);
  const items = humanTurn();
  const thread = await mount('idle', { items });
  expect(insertButton()).not.toBeNull();
  expect(await press('Escape')).toBe(false);
  expect(insertButton()).not.toBeNull();
  await act(async () => {
    input().blur();
    input().focus();
  });
  expect(insertButton()).not.toBeNull();
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);
  await type('');
  expect(insertButton()).not.toBeNull();
  await mount('idle');
  // Revisiting the same reply (even under a new owner sequence) still shows a suggestion.
  await mount('idle', { items: [items[0], { ...items[1], seq: 3 }], thread });
  expect(insertButton()).not.toBeNull();
  expect(requests()).toHaveLength(2);
});

it('restores the cached suggestion as placeholder after typing and clearing without extra requests', async () => {
  model(followUp);
  const items = humanTurn();
  await mount('idle', { items });
  expect(insertButton()).not.toBeNull();
  expect(requests()).toHaveLength(1);

  // Typing hides the ghost placeholder; clearing brings it back immediately without re-asking the host.
  vi.mocked(invoke).mockImplementation(async (command) =>
    command === 'suggest_next_message' ? new Promise(() => {}) : null,
  );
  await type('my own draft');
  expect(insertButton()).toBeNull();
  expect(input().value).toBe('my own draft');
  await type('');
  expect(input().value).toBe('');
  expect(insertButton()).not.toBeNull();
  expect(requests()).toHaveLength(1);

  // Pressing Escape on an empty box does not hide or disable the placeholder either.
  expect(await press('Escape')).toBe(false);
  expect(insertButton()).not.toBeNull();

  // Pasting plain text and clearing also restores the placeholder without dismissing.
  await act(async () => {
    const paste = new Event('paste', { bubbles: true, cancelable: true });
    Object.defineProperty(paste, 'clipboardData', {
      value: { files: [], getData: (kind: string) => (kind === 'text/plain' ? 'pasted text' : '') },
    });
    input().dispatchEvent(paste);
  });
  await type('pasted text');
  expect(insertButton()).toBeNull();
  await type('');
  expect(insertButton()).not.toBeNull();

  // Cancelled IME composition hides during composition and restores immediately without re-asking.
  await act(async () => {
    input().dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
  });
  expect(insertButton()).toBeNull();
  expect(await press('Tab')).toBe(false);
  await act(async () => {
    input().dispatchEvent(new CompositionEvent('compositionend', { bubbles: true }));
  });
  expect(insertButton()).not.toBeNull();
  expect(requests()).toHaveLength(1);

  // Typing @ or / (opening the completer) and clearing restores immediately without re-asking.
  await type('@');
  expect(insertButton()).toBeNull();
  await type('');
  expect(insertButton()).not.toBeNull();
  await type('/');
  expect(insertButton()).toBeNull();
  await type('');
  expect(insertButton()).not.toBeNull();
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);
  expect(requests()).toHaveLength(1);
});

it('ignores stale dismissed/consumed localStorage keys from older builds when the box is empty', async () => {
  model(followUp);
  const items = humanTurn();
  const thread = makeThread('idle');
  localStorage.setItem(`river-pilot:draft-suggestion:dismissed:${thread.id}`, items[1].id);
  localStorage.setItem(`river-pilot:draft-suggestion:consumed:${thread.id}`, items[1].id);
  await mount('idle', { items, thread });
  expect(insertButton()).not.toBeNull();
  expect(requests()).toHaveLength(1);
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);
});

it.each(['saved', 'already cleared'])(
  'restores a suggestion after clearing an accepted draft or a new user draft (%s)',
  async (state) => {
    model(followUp);
    const items = humanTurn();
    const thread = makeThread('idle');
    const text = state === 'saved' ? followUp : '';
    loadDrafts([{ threadId: thread.id, rev: 1, text, attachments: [] }]);
    localStorage.setItem(`river-pilot:draft-suggestion:consumed:${thread.id}`, items[1].id);
    await mount('idle', { thread, items });
    if (state === 'saved') {
      expect(input().value).toBe(followUp);
      expect(requests()).toHaveLength(0);
      await type('');
    }
    expect(await press('Tab')).toBe(true);
    expect(input().value).toBe(followUp);
    await type('');
    expect(insertButton()).not.toBeNull();
    // Typing something else hides the placeholder, and clearing it restores the placeholder.
    await type('Something else');
    expect(insertButton()).toBeNull();
    await type('');
    expect(insertButton()).not.toBeNull();
    expect(await press('Tab')).toBe(true);
    expect(input().value).toBe(followUp);
    expect(requests()).toHaveLength(1);
  },
);

it('recovers a visible preview after revisiting, including after clearing an accepted draft', async () => {
  model(followUp);
  const items = humanTurn();
  const thread = await mount('idle', { items });
  expect(insertButton()).not.toBeNull();

  await mount('idle');
  expect(insertButton()).toBeNull();
  await mount('idle', { thread, items });
  expect(insertButton()).not.toBeNull();
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);
  await press('z', { metaKey: true });
  await mount('idle');
  await mount('idle', { thread, items });
  expect(input().value).toBe('');
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);
  expect(invoke).not.toHaveBeenCalledWith('compose_send', expect.anything());
});

it('revalidates an accepted suggestion if the window was hidden before the draft was cleared', async () => {
  model(followUp);
  const items = humanTurn();
  await mount('idle', { items });
  expect(await press('Tab')).toBe(true);
  const visibility = vi.spyOn(document, 'visibilityState', 'get');
  try {
    visibility.mockReturnValue('hidden');
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'));
    });
    await type('');
    model(null);
    visibility.mockReturnValue('visible');
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'));
    });
    expect(requests()).toHaveLength(2);
    expect(insertButton()).toBeNull();
    expect(await press('Tab')).toBe(false);
  } finally {
    visibility.mockRestore();
  }
});

it.each(['hidden', 'offline'] as const)(
  'recovers the same reply when a pending preview returns while the pane is %s',
  async (reason) => {
    let deliver!: (text: string) => void;
    model(
      new Promise<string>((resolve) => {
        deliver = resolve;
      }),
    );
    const items = humanTurn();
    await mount('idle', { items, thread: { ...makeThread('idle'), host: 'peer' } });
    const visibility = vi.spyOn(document, 'visibilityState', 'get');
    async function showPane(show: boolean) {
      if (reason === 'hidden') {
        visibility.mockReturnValue(show ? 'visible' : 'hidden');
        await act(async () => {
          document.dispatchEvent(new Event('visibilitychange'));
        });
      } else {
        await act(async () =>
          setHostsForTest({
            hosts: [{ id: 'peer', name: 'Peer', state: show ? 'connected' : 'reconnecting' }],
          }),
        );
      }
    }
    try {
      await showPane(false);
      await act(async () => deliver(followUp));
      expect(insertButton()).toBeNull();
      expect(requests()).toHaveLength(1);
      await showPane(true);
      expect(insertButton()).not.toBeNull();
      expect(await press('Tab')).toBe(true);
      expect(input().value).toBe(followUp);
      expect(requests()).toHaveLength(2);
    } finally {
      visibility.mockRestore();
      if (reason === 'offline') await act(async () => setHostsForTest({}));
    }
  },
);

it('shows suggestions in unfocused split panes, without stealing focus', async () => {
  model(followUp);
  const items = humanTurn();
  const thread = await mount('idle', { items, chat: { focused: false } });
  expect(requests()).toHaveLength(1);
  expect(insertButton()).not.toBeNull();
  // Rendering the unfocused pane again keeps the preview without asking again.
  await mount('idle', { thread, items, chat: { focused: false } });
  expect(requests()).toHaveLength(1);
  expect(insertButton()).not.toBeNull();
});

it('replaces an in-flight preview when the host model changes on the same reply', async () => {
  let deliver!: (text: string) => void;
  model(new Promise<string>((resolve) => (deliver = resolve)));
  const items = humanTurn();
  const thread = await mount('idle', { items, config: { nextMessage: { model: 'gpt-5.4-mini' } } });
  model(followUp);
  await mount('idle', { thread, items, config: { nextMessage: { model: 'gpt-6-luna' } } });
  expect(requests()).toHaveLength(2);
  await act(async () => deliver('Previous model response.'));
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);

  await mount('idle', { thread, items, config: { nextMessage: { model: '' } } });
  expect(input().value).toBe(followUp);
  await type('');
  expect(insertButton()).toBeNull();
  expect(requests()).toHaveLength(2);
});

it.each([
  { model: 'gemini-4-carbon', defaultModel: 'gpt-6-astra' },
  { model: 'claude-opus-4-6', defaultModel: 'gpt-6-astra' },
  { model: '', defaultModel: 'gemini-4-neon' },
  { model: 'moonshotai/Kimi-K3.1-Pro', defaultModel: 'gpt-6-astra' },
])('uses the single Tab completion model for $model with default $defaultModel', async (route) => {
  model(followUp);
  const items = humanTurn();
  const thread = { ...makeThread('idle'), model: route.model };
  const render = (completionModel: string) =>
    mount('idle', {
      thread,
      items,
      config: { defaultModel: route.defaultModel, nextMessage: { model: completionModel } },
    });
  await render('');
  expect(requests()).toHaveLength(0);
  await render('gemini-4-hydrogen');
  expect(insertButton()).not.toBeNull();
  expect(requests()).toHaveLength(1);
  await render('claude-haiku-4-5');
  expect(insertButton()).not.toBeNull();
  expect(requests()).toHaveLength(2);
  await render('');
  expect(insertButton()).toBeNull();
  expect(requests()).toHaveLength(2);
});

it('asks a linked host independently of this host’s completion model', async () => {
  const items = humanTurn();
  const thread = { ...makeThread('idle'), host: 'peer', model: 'claude-opus-4-6' };
  const config = { nextMessage: { model: '' } };
  model(followUp);
  await mount('idle', { thread, items, config });
  expect(requests()).toEqual([['suggest_next_message', { threadId: thread.id, replySeq: 2 }]]);
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);
});

it('can recover a missed host result when the user revisits the reply', async () => {
  model(null);
  const items = humanTurn();
  const thread = await mount('idle', { items });
  await mount('idle', { thread, items });
  expect(requests()).toHaveLength(1);
  expect(insertButton()).toBeNull();
  await mount('idle');
  model(followUp);
  await mount('idle', { thread, items });
  expect(insertButton()).not.toBeNull();
  expect(requests()).toHaveLength(2);
});

it.each([
  ['image/png', '', true],
  ['image/png', '\n\n', true],
  ['image/png', 'my unfinished caption', false],
  ['application/pdf', '', false],
] as const)('handles a restored %s chip with caption "%s"', async (mediaType, caption, offered) => {
  model(followUp);
  const thread = makeThread('idle');
  const name = 'File';
  const path = '/test/attachments/' + 'a'.repeat(64);
  const link = `[${name}](<${path}>)`;
  // The chip as the message box shows it.
  const chip = chipText(name, false);
  const text = `${link} ${caption}`;
  const attachments = [{ name, path, mediaType }];
  loadDrafts([{ threadId: thread.id, rev: 1, text, attachments }]);
  await mount('idle', { thread, items: humanTurn() });
  expect(!!insertButton()).toBe(offered);
  expect(requests()).toHaveLength(offered ? 1 : 0);
  if (offered) {
    expect(await press('Tab')).toBe(true);
    const beforePrompt = caption ? text : link + '\n';
    expect(input().value).toBe(beforePrompt.replace(link, chip) + followUp);
    expect(composerDraft(thread)).toMatchObject({ text: beforePrompt + followUp, attachments });
    expect(await press('z', { metaKey: true })).toBe(true);
    expect(insertButton()).not.toBeNull();
    // Typing a caption hides the suggestion; clearing the caption back to the image chip restores it.
    await type(`${chip} my caption`);
    expect(insertButton()).toBeNull();
    await type(`${chip} ${caption}`);
    expect(insertButton()).not.toBeNull();
    expect(requests()).toHaveLength(1);
  }
  expect(composerDraft(thread)).toMatchObject({ text, attachments });
});

it('tracks frontend debug state through typing, clearing, Tab accept, and Escape without dismissing', async () => {
  model(followUp);
  showInlineTabStatus.set('on');
  const pill = () => container.querySelector<HTMLButtonElement>('.tab-debug-pill');
  await mount('idle', { items: humanTurn(), chat: { devDebug: true } });
  expect(pill()?.classList.contains('phase-ready')).toBe(true);
  expect(pill()?.textContent).toMatch(/^Tab: ready \d+ms$/);

  expect(await press('Escape')).toBe(false);
  expect(pill()?.classList.contains('phase-ready')).toBe(true);

  await type('drafting');
  expect(pill()?.classList.contains('phase-blocked')).toBe(true);
  expect(pill()?.textContent).toBe('Tab: blocked (draft_occupied)');

  await type('');
  expect(pill()?.classList.contains('phase-ready')).toBe(true);
  expect(pill()?.textContent).toMatch(/^Tab: ready \d+ms$/);

  expect(await press('Tab')).toBe(true);
  expect(pill()?.classList.contains('phase-accepted')).toBe(true);
  expect(pill()?.textContent).toBe('Tab: accepted (accepted_into_draft)');

  await type('');
  expect(pill()?.classList.contains('phase-ready')).toBe(true);
  await type('something else');
  expect(pill()?.classList.contains('phase-blocked')).toBe(true);
  expect(pill()?.textContent).toBe('Tab: blocked (draft_occupied)');
  await type('');
  expect(pill()?.classList.contains('phase-ready')).toBe(true);
  expect(requests()).toHaveLength(1);
});

it('waits while a recovered draft is occupied and fetches the suggestion once cleared', async () => {
  model(followUp);
  const thread = makeThread('idle');
  loadDrafts([{ threadId: thread.id, rev: 1, text: 'Already drafting', attachments: [] }]);
  await mount('idle', { thread, items: humanTurn() });
  expect(input().value).toBe('Already drafting');
  expect(insertButton()).toBeNull();
  expect(requests()).toHaveLength(0);
  await type('');
  expect(insertButton()).not.toBeNull();
  expect(requests()).toHaveLength(1);
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);
});

it('allows suggestions for failed-PR nudges while keeping other open-task nudges quiet', async () => {
  model(followUp);
  const items = humanTurn();
  for (const task of [
    'PR #26358: checks failed',
    'PR #41: checks failed / PR #42: checks failed',
  ]) {
    const thread = {
      ...makeThread('idle'),
      nudge: { task, due: '2026-11-30T09:37:31.175Z', request: 'req-1' },
    };
    await mount('idle', { thread, items });
    expect(insertButton()).not.toBeNull();
    expect(await press('Tab')).toBe(true);
    expect(input().value).toBe(followUp);
  }
  const beforeBlocked = requests().length;
  for (const nudge of [
    { task: 'PR #26358: checks pending', due: '2026-11-30T09:37:31.175Z' },
    { task: 'PR #41: checks failed / PR #42: checks pending' },
    { task: 'worktree /tmp has an unfinished merge (1 conflicted files) / PR #41: checks failed' },
    { task: 'PR #41: checks failed / plan task "fix" in_progress' },
    { task: 'request from Parent (r1): check / PR #41: checks failed' },
    { task: '' },
  ]) {
    const thread = { ...makeThread('idle'), nudge };
    await mount('idle', { thread, items });
    expect(insertButton()).toBeNull();
  }
  expect(requests()).toHaveLength(beforeBlocked);
});

it('does not request for ticks, blocked turns, empty model or when turned off', async () => {
  const items = humanTurn();
  await mount('idle', { items, config: { nextMessage: { model: '' } } });
  expect(requests()).toHaveLength(0);
  await act(async () => suggestMyNextMessage.set('off'));
  await mount('idle', { items });
  expect(requests()).toHaveLength(0);
  await mount('idle');
  await act(async () => model(followUp));
  await mount('idle', { items: [sent('Tick', { scheduled: true }), items[1]] });
  await mount('idle', {
    thread: { ...makeThread('idle'), persistent: { tickSecs: 3600 } },
    items: [
      sent('Tick', {
        scheduled: true,
        message: { type: 'notice', notice: { kind: 'tick', minutes: 60 } },
      }),
      items[1],
    ],
  });
  await mount('idle', { items: [...items, sent('New work', { seq: 3 })] });
  await mount('idle', { items, chat: { hasOpenNeed: true } });
  await mount('waiting', { items });
  expect(requests()).toHaveLength(0);
});

it('requests a suggestion after a real human turn on a persistent thread with an armed tick', async () => {
  model(followUp);
  const items = humanTurn();
  const armedTick = {
    until: '2099-01-01T00:00:00.000Z',
    reminder: 'tick',
    pending: false,
    tick: true,
  };
  const thread = await mount('idle', {
    thread: {
      ...makeThread('idle'),
      persistent: { tickSecs: 3600 },
      sleep: armedTick,
      requestId: items[0].id,
    },
    items,
  });
  expect(requests()).toEqual([['suggest_next_message', { threadId: thread.id, replySeq: 2 }]]);
  expect(insertButton()).not.toBeNull();

  // Non-tick sleep and dated reminders still suppress suggestions.
  await mount('idle', {
    thread: {
      ...makeThread('idle'),
      sleep: { ...armedTick, tick: false },
      requestId: items[0].id,
    },
    items,
  });
  await mount('idle', {
    thread: {
      ...makeThread('idle'),
      persistent: { tickSecs: 3600 },
      sleep: armedTick,
      reminder: { until: '2099-01-01T00:00:00.000Z', text: 'follow up' },
      requestId: items[0].id,
    },
    items,
  });
  expect(requests()).toHaveLength(1);
});

it('lets the host verify a human prompt outside the loaded transcript page', async () => {
  model(followUp);
  const items = [sent('', { kind: 'tool', seq: 20 }), { ...humanTurn()[1], seq: 21 }];
  await mount('idle', { items });
  expect(requests()).toHaveLength(0);
  const thread = await mount('idle', { items, before: 20 });
  expect(requests()).toEqual([['suggest_next_message', { threadId: thread.id, replySeq: 21 }]]);
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);
});

it('suggests while waiting on background tools, while delegating, and after interrupted resumes', async () => {
  model(followUp);
  const prompt = sent('Investigate scroll shift', { seq: 1 });
  const earlierTool = sent('swift repro', { kind: 'tool', seq: 2, state: 'running' });
  const heldReply = sent('Found the root cause. Want me to implement it?', {
    kind: 'assistant',
    seq: 3,
    reply: false,
  });
  // Actively sampling (waitingOnTools = false) stays blocked.
  await mount('running', {
    thread: { ...makeThread('running'), runningTools: ['stuck-tool'], waitingOnTools: false },
    items: [prompt, earlierTool, heldReply],
  });
  expect(requests()).toHaveLength(0);

  // Waiting on background tools after a completed reply triggers a suggestion.
  const waitingThread = await mount('running', {
    thread: { ...makeThread('running'), runningTools: ['stuck-tool'], waitingOnTools: true },
    items: [prompt, earlierTool, heldReply],
  });
  expect(requests()).toEqual([
    ['suggest_next_message', { threadId: waitingThread.id, replySeq: 3 }],
  ]);
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);

  // Delegating with outstanding child requests and a completed reply triggers a suggestion.
  const delegatingItems = humanTurn();
  const delegatingThread = await mount('delegating', {
    thread: makeThread('delegating'),
    items: delegatingItems,
    chat: {
      outstandingRequests: [
        { id: 'r1', callerId: 'p', threadId: 'child-1', state: 'active', summary: 'Run tests' },
      ],
    },
  });
  expect(requests()).toHaveLength(2);
  expect(requests()[1]).toEqual([
    'suggest_next_message',
    { threadId: delegatingThread.id, replySeq: 2 },
  ]);
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);

  // Idle after an interrupted-turn recovery notice triggers a suggestion.
  const interrupted = sent('Interrupted ~15s ago. Resume unfinished work.', {
    seq: 4,
    interruptedAt: '2026-12-02T12:28:14.587Z',
    message: {
      type: 'notice',
      notice: { kind: 'interrupted', since: '2026-12-02T12:28:14.587Z' },
    },
  });
  const resumedReply = { ...delegatingItems[1], id: 'resumed-reply', seq: 5 };
  const resumedThread = await mount('idle', {
    items: [prompt, interrupted, resumedReply],
  });
  expect(requests()).toHaveLength(3);
  expect(requests()[2]).toEqual([
    'suggest_next_message',
    { threadId: resumedThread.id, replySeq: 5 },
  ]);
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);

  // Settling from delegating/backgroundWork -> idle on the same replyId/replySeq re-queries
  // (e.g. if an older daemon returned null while delegating or the model abstained).
  model(null);
  const settleItems = humanTurn();
  const settling = await mount('delegating', {
    thread: makeThread('delegating'),
    items: settleItems,
    chat: {
      outstandingRequests: [
        { id: 'r2', callerId: 'p', threadId: 'child-2', state: 'active', summary: 'Run CI' },
      ],
    },
  });
  expect(requests()).toHaveLength(4);
  expect(insertButton()).toBeNull();
  model(followUp);
  await mount('idle', {
    thread: { ...settling, status: 'idle' },
    items: settleItems,
  });
  expect(requests()).toHaveLength(5);
  expect(requests()[4]).toEqual(['suggest_next_message', { threadId: settling.id, replySeq: 2 }]);
  expect(insertButton()).not.toBeNull();
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);
});

it('shows a still-current reply after six seconds without changing or sending the draft', async () => {
  vi.useFakeTimers();
  try {
    let deliver!: (text: string) => void;
    model(
      new Promise<string>((resolve) => {
        deliver = resolve;
      }),
    );
    await mount('idle', { items: humanTurn() });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(6_000);
    });
    expect(insertButton()).toBeNull();
    await act(async () => deliver(followUp));
    expect(insertButton()).not.toBeNull();
    expect(input().value).toBe('');
    expect(invoke).not.toHaveBeenCalledWith('compose_send', expect.anything());
  } finally {
    vi.useRealTimers();
  }
});

it.each(['typing', 'switch', 'timeout', 'disable'] as const)(
  'drops a pending preview after %s',
  async (reason) => {
    let resolve!: (text: string) => void;
    const result = new Promise<string>((r) => {
      resolve = r;
    });
    if (reason === 'timeout') vi.useFakeTimers();
    try {
      model(result);
      const items = humanTurn();
      await mount('idle', { items });
      expect(requests()).toHaveLength(1);
      expect(input().placeholder).toBe('Tell your agent what to do…');
      if (reason === 'typing') await type('my own draft');
      if (reason === 'switch') await mount('idle');
      if (reason === 'timeout')
        await act(async () => {
          await vi.advanceTimersByTimeAsync(SUGGESTION_WAIT_MS);
        });
      if (reason === 'disable') await act(async () => suggestMyNextMessage.set('off'));
      await act(async () => resolve(followUp));
      expect(input().value).toBe(reason === 'typing' ? 'my own draft' : '');
      expect(insertButton()).toBeNull();
      expect(requests()).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  },
);

it('restores a pending preview once typed text is cleared or IME composition ends empty, and keeps it on Escape', async () => {
  let resolve!: (text: string) => void;
  const result = new Promise<string>((r) => {
    resolve = r;
  });
  model(result);
  const items = humanTurn();
  await mount('idle', { items });
  expect(requests()).toHaveLength(1);

  // Escape while pending does not cancel or disable the suggestion.
  expect(await press('Escape')).toBe(false);

  // Typing while pending cancels the in-flight ticket; clearing re-requests once empty.
  await type('my own draft');
  await type('');
  expect(requests()).toHaveLength(2);

  // Cancelled IME composition hides during composition, then restores once empty.
  await act(async () => {
    input().dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
  });
  expect(await press('Tab')).toBe(false);
  await act(async () => {
    input().dispatchEvent(new CompositionEvent('compositionend', { bubbles: true }));
  });
  expect(requests()).toHaveLength(3);

  await act(async () => resolve(followUp));
  expect(input().value).toBe('');
  expect(insertButton()).not.toBeNull();
  expect(await press('Tab')).toBe(true);
  expect(input().value).toBe(followUp);
});

it('waits nine seconds for the host, a second past the host’s own eight', () => {
  expect(SUGGESTION_WAIT_MS).toBe(9_000);
});

it.each(['status', 'openNeed'] as const)(
  're-reads the cached preview after a transient %s eligibility flicker',
  async (reason) => {
    let deliver!: (text: string) => void;
    model(
      new Promise<string>((resolve) => {
        deliver = resolve;
      }),
    );
    const items = humanTurn();
    const thread = await mount('idle', { items });
    expect(requests()).toHaveLength(1);

    // Transiently ineligible while the first preview is in flight.
    if (reason === 'status') await mount('running', { thread, items });
    else await mount('idle', { thread, items, chat: { hasOpenNeed: true } });

    // Stale in-flight delivery while ineligible is ignored.
    await act(async () => deliver(followUp));
    expect(insertButton()).toBeNull();

    // Once eligible again on the same settled reply, re-read the host's cached preview.
    model(followUp);
    await mount('idle', { thread, items });
    expect(requests()).toHaveLength(2);
    expect(insertButton()).not.toBeNull();
    expect(await press('Tab')).toBe(true);
    expect(input().value).toBe(followUp);
  },
);

it('stays quiet when the host abstains or the command is unavailable', async () => {
  // No suggestion, as past any of the host's limits: Tab and typing work as ever.
  model(null);
  const thread = await mount('idle', { items: humanTurn() });
  expect(insertButton()).toBeNull();
  expect(await press('Tab')).toBe(false);
  await type('Keep going');
  expect(input().value).toBe('Keep going');
  expect(composerDraft(thread).text).toBe('Keep going');
  await type('');
  vi.mocked(invoke).mockImplementation(async (cmd) => {
    if (cmd === 'suggest_next_message') throw new Error('Unknown command');
    return null;
  });
  await mount('idle', { items: humanTurn() });
  expect(input().placeholder).toBe('Tell your agent what to do…');
  expect(await press('Tab')).toBe(false);
  expect(fail).not.toHaveBeenCalled();
});

const task = (id: string, status: PlanTask['status']): PlanTask => ({
  id,
  content: `task ${id}`,
  status,
});

it('counts plan steps without cancelled tasks', () => {
  expect(
    planProgress([
      task('a', 'completed'),
      task('b', 'cancelled'),
      task('c', 'in_progress'),
      task('d', 'pending'),
    ]),
  ).toMatchObject({ step: 2, total: 3, current: { id: 'c' }, next: { id: 'd' } });
  expect(planProgress([task('a', 'completed'), task('b', 'pending')])).toMatchObject({
    step: 1,
    total: 2,
    current: undefined,
    next: { id: 'b' },
  });
  expect(planProgress([task('a', 'cancelled')])).toBeUndefined();
});

it('recalls only text the user typed', () => {
  expect(
    lastSentText([
      sent('typed'),
      sent('answer', { answerTo: 'question-1' }),
      sent('from a peer', { from: 'other-thread' }),
      { ...sent('reply'), kind: 'assistant' },
    ]),
  ).toBe('typed');
});

it("shows the thread's active plan from the plan store and opens it", async () => {
  const plan: Artifact = {
    id: 'plan-1',
    threadId: 't1',
    kind: 'plan',
    state: 'active',
    title: 'Explain',
    text: '',
    summary: '',
    revision: 1,
    at: '2026-11-02T20:27:00.000Z',
    todos: [task('a', 'in_progress'), task('b', 'pending'), task('c', 'pending')],
  };
  const done: Artifact = { ...plan, id: 'plan-0', state: 'completed', at: '2026-11-03T00:00:00Z' };
  // The store has a newer copy than the thread's details.
  vi.mocked(workflow).mockImplementation(async () => ({
    ...plan,
    todos: [task('a', 'completed'), task('b', 'in_progress'), task('c', 'pending')],
  }));
  const open = vi.fn();
  await act(async () => root.render(<PlanStrip artifacts={[done, plan]} open={open} />));
  const strip = container.querySelector<HTMLElement>('.plan-strip')!;
  expect(workflow).toHaveBeenCalledWith('', 'plan', { id: 'plan-1' });
  expect(strip.querySelector('.plan-strip-count')?.textContent).toBe('1 of 3 done');
  expect(
    [...strip.querySelectorAll('.plan-strip-tasks li')].map((task) => [
      task.textContent,
      task.querySelector('[role="img"]')?.getAttribute('aria-label'),
    ]),
  ).toEqual([
    ['task a', 'Done'],
    ['task b', 'In progress'],
    ['task c', 'To do'],
  ]);
  await act(async () => strip.querySelector<HTMLButtonElement>('.plan-strip-heading')!.click());
  expect(open).toHaveBeenCalledExactlyOnceWith('artifact:plan-1');
  await act(async () => root.render(<PlanStrip artifacts={[done]} open={open} />));
  expect(container.querySelector('.plan-strip')).toBeNull();
});

it('fits textarea height via an off-flow mirror without collapsing the live textarea', () => {
  const area = document.createElement('textarea');
  area.value = 'line 1\nline 2\nline 3';
  area.style.boxSizing = 'border-box';
  area.style.borderTopWidth = '1px';
  area.style.borderBottomWidth = '1px';
  area.style.height = '180px';
  container.append(area);
  Object.defineProperty(area, 'clientWidth', { configurable: true, value: 400 });

  const writes: string[] = [];
  const styleProto = Object.getPrototypeOf(area.style) as CSSStyleDeclaration;
  const descriptor = Object.getOwnPropertyDescriptor(styleProto, 'height')!;
  Object.defineProperty(area.style, 'height', {
    configurable: true,
    get() {
      return descriptor.get!.call(this) as string;
    },
    set(value: string) {
      writes.push(value);
      descriptor.set!.call(this, value);
    },
  });

  // Simulate mirror measurement (240px scrollHeight, plus 1px fractional-zoom rounding).
  const scrollHeightSpy = vi
    .spyOn(HTMLTextAreaElement.prototype, 'scrollHeight', 'get')
    .mockImplementation(function (this: HTMLTextAreaElement) {
      if (this === area) return 180;
      if (this.style.height === 'auto') return 240;
      const h = parseFloat(this.style.height) || 0;
      return Math.max(243, h);
    });
  const clientHeightSpy = vi
    .spyOn(HTMLTextAreaElement.prototype, 'clientHeight', 'get')
    .mockImplementation(function (this: HTMLTextAreaElement) {
      if (this === area) return 180;
      return parseFloat(this.style.height) || 0;
    });

  try {
    fitTextHeight(area);
    // Live textarea was never collapsed to 'auto' or '0'; target is 240 + 2 (borders) + 1 (rounding).
    expect(writes).toEqual(['243px']);
    // No leftover mirror in document.body.
    expect(document.body.querySelectorAll('textarea')).toHaveLength(1);

    // Calling again at the same measured height makes no style write.
    fitTextHeight(area);
    expect(writes).toEqual(['243px']);
  } finally {
    scrollHeightSpy.mockRestore();
    clientHeightSpy.mockRestore();
  }
});

it('locks the parent height and preserves internal scroll position while fitting a textarea', () => {
  const wrapper = document.createElement('div');
  wrapper.style.minHeight = '40px';
  const area = document.createElement('textarea');
  wrapper.append(area);
  container.append(wrapper);

  vi.spyOn(wrapper, 'getBoundingClientRect').mockReturnValue({
    height: 210,
    width: 600,
    top: 0,
    left: 0,
    bottom: 210,
    right: 600,
    x: 0,
    y: 0,
    toJSON: () => ({}),
  });
  let scrollTop = 140;
  Object.defineProperty(area, 'scrollTop', {
    get: () => scrollTop,
    set: (value: number) => {
      scrollTop = value;
    },
    configurable: true,
  });
  let minHeightDuringMeasure = '';
  let heightDuringMeasure = '';
  Object.defineProperty(area, 'scrollHeight', {
    get: () => {
      minHeightDuringMeasure = wrapper.style.minHeight;
      heightDuringMeasure = area.style.height;
      scrollTop = 0;
      return 480;
    },
    configurable: true,
  });

  fitTextHeight(area, 2);

  expect(minHeightDuringMeasure).toBe('210px');
  expect(heightDuringMeasure).toBe('auto');
  expect(area.style.height).toBe('482px');
  expect(area.scrollTop).toBe(140);
  expect(wrapper.style.minHeight).toBe('40px');

  fitTextHeight(area, 0, '0');
  expect(heightDuringMeasure).toBe('0px');
  expect(area.style.height).toBe('480px');
});

it('keeps the dock off negative marginTop and reuses the composer ResizeObserver across keystrokes', async () => {
  const observed = new Map<Element, number>();
  const disconnected = new Map<Element, number>();
  vi.stubGlobal(
    'ResizeObserver',
    class {
      private targets: Element[] = [];
      observe(target: Element) {
        this.targets.push(target);
        observed.set(target, (observed.get(target) ?? 0) + 1);
      }
      disconnect() {
        for (const target of this.targets) {
          disconnected.set(target, (disconnected.get(target) ?? 0) + 1);
        }
        this.targets = [];
      }
    },
  );
  await mount('idle');
  const textarea = input();
  const dock = container.querySelector<HTMLElement>('.conversation-dock')!;
  expect(dock.style.marginTop).toBe('');
  const beforeObserve = observed.get(textarea) ?? 0;
  const beforeDisconnect = disconnected.get(textarea) ?? 0;

  await type('line 1\nline 2\nline 3');
  await type('line 1\nline 2\nline 3a');
  await type('line 1\nline 2\nline 3ab');

  expect(dock.style.marginTop).toBe('');
  expect(observed.get(textarea)).toBe(beforeObserve);
  expect(disconnected.get(textarea) ?? 0).toBe(beforeDisconnect);
});

it('skips collapsing and refitting textarea height while appending text that still fits', async () => {
  await mount('idle');
  const box = input();
  const parent = box.parentElement!;
  let scrollHeight = 52;
  Object.defineProperty(box, 'clientHeight', { get: () => 52, configurable: true });
  Object.defineProperty(box, 'scrollHeight', { get: () => scrollHeight, configurable: true });
  const parentMeasure = vi.spyOn(parent, 'getBoundingClientRect').mockReturnValue({
    height: 52,
    width: 600,
    top: 0,
    left: 0,
    right: 600,
    bottom: 52,
    x: 0,
    y: 0,
    toJSON: () => ({}),
  });

  await type('hello');
  parentMeasure.mockClear();

  // Appending characters on the same line skips fitTextHeight completely.
  await type('hello world');
  await type('hello world!');
  expect(parentMeasure).not.toHaveBeenCalled();

  // Wrapping to a taller line triggers a refit.
  scrollHeight = 80;
  await type('hello world!\nnext line');
  expect(parentMeasure).toHaveBeenCalledTimes(1);
  expect(box.style.height).toBe('80px');

  // Deleting text can shrink the box, so it refits too.
  scrollHeight = 52;
  await type('hello');
  expect(parentMeasure).toHaveBeenCalledTimes(2);
  expect(box.style.height).toBe('52px');
});
