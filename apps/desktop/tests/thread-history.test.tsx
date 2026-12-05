// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ThreadChat } from '../src/ThreadChat';
import { invoke } from '@tauri-apps/api/core';
import { act as dispatch } from '../src/api';
import { createTranscriptCache, type TranscriptPage } from '../src/transcripts';
import { defaultConfig, type Item, type Thread } from '../src/types';

vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => true) }));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();
const save = vi.fn(async () => makeThread());
const openPalette = vi.fn();

function makeThread(id: string = crypto.randomUUID()): Thread {
  return {
    id,
    title: id,
    cwd: '/tmp',
    model: '',
    effort: '',
    window: 0,
    contextWindow: null,
    instructions: '',
    placement: 'active',
    hold: '',
    position: 0,
    draft: 'A new request',
    document: '',
    scroll: 0,
    status: 'idle',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((done, failed) => {
    resolve = done;
    reject = failed;
  });
  return { promise, resolve, reject };
}

function message(threadId: string, seq: number): Item {
  return {
    threadId,
    seq,
    id: `item-${seq}`,
    kind: 'assistant',
    state: 'complete',
    text: `Message ${seq}`,
  };
}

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

function render(
  thread: Thread,
  transcripts: ReturnType<typeof createTranscriptCache>,
  controlItems: Item[] = [],
) {
  return act(async () =>
    root.render(
      <ThreadChat
        key={thread.id}
        thread={thread}
        transcripts={transcripts}
        controlItems={controlItems}
        queued={[]}
        detailsError=""
        save={save}
        fail={fail}
        config={defaultConfig}
        openPalette={openPalette}
      />,
    ),
  );
}

function transcriptLayout() {
  const height = () =>
    40 + container.querySelectorAll('.messages-content > [data-item-id]').length * 100;
  vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.matches('.messages') ? 400 : 0;
  });
  vi.spyOn(HTMLElement.prototype, 'scrollHeight', 'get').mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.matches('.messages') ? height() : 0;
  });
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
    this: HTMLElement,
  ) {
    const viewport = container.querySelector<HTMLElement>('.messages');
    const top = viewport?.scrollTop ?? 0;
    if (this.matches('.messages')) return new DOMRect(0, 0, 600, 400);
    if (this.matches('.messages-content')) return new DOMRect(0, -top, 600, height());
    if (this.hasAttribute('data-transcript-history')) return new DOMRect(0, -top, 600, 40);
    if (this.hasAttribute('data-item-id')) {
      const rows = [...container.querySelectorAll('.messages-content > [data-item-id]')];
      return new DOMRect(0, 40 + rows.indexOf(this) * 100 - top, 600, 100);
    }
    return new DOMRect();
  });
}

async function scrollHistory(top: number) {
  await act(async () => {
    const viewport = container.querySelector<HTMLElement>('.messages')!;
    viewport.style.padding = '0px';
    viewport.scrollTop = top;
    viewport.dispatchEvent(new Event('scroll', { bubbles: true }));
  });
}

it('shows cold loading only after a beat and blocks click and keyboard submission until history is ready', async () => {
  const thread = makeThread();
  const response = deferred<TranscriptPage>();
  const fetch = vi.fn(() => response.promise);
  const transcripts = createTranscriptCache(fetch);
  await render(thread, transcripts);
  // A page that arrives at once never flashes a placeholder; a slow one shows it.
  expect(container.querySelector('[role="status"]')).toBeNull();
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 350));
  });
  expect(container.querySelector('[role="status"]')?.textContent).toContain('Loading messages');
  const button = container.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!;
  expect(button.disabled).toBe(true);
  const composer = container.querySelector('textarea[aria-label="Message"]')!;
  await act(async () => {
    composer.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    composer.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', metaKey: true, bubbles: true }),
    );
    button.click();
  });
  expect(dispatch).not.toHaveBeenCalled();
  expect(invoke).not.toHaveBeenCalledWith('compose_send', expect.anything());
  await act(async () => {
    response.resolve({ threadId: thread.id, items: [message(thread.id, 100)], before: 100 });
    await transcripts.ensure(thread.id);
  });
  expect(container.querySelector('.messages')?.getAttribute('data-history-loaded')).toBe('true');
  expect(button.disabled).toBe(false);
  expect(fetch).toHaveBeenCalledOnce();
  expect(fail).not.toHaveBeenCalled();
});

it('does not send when Enter confirms an input-method candidate', async () => {
  const thread = makeThread();
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [message(thread.id, 100)],
    before: null,
  }));
  await transcripts.ensure(thread.id);
  await render(thread, transcripts);
  const composer = container.querySelector('textarea[aria-label="Message"]')!;
  const enter = (init: KeyboardEventInit) => {
    const event = new KeyboardEvent('keydown', {
      key: 'Enter',
      bubbles: true,
      cancelable: true,
      ...init,
    });
    composer.dispatchEvent(event);
    return event;
  };
  // Chromium marks the confirming Enter as composing; WebKit only sets keyCode 229.
  for (const init of [{ isComposing: true }, { keyCode: 229 }]) {
    let event!: KeyboardEvent;
    await act(async () => {
      event = enter(init);
    });
    expect(event.defaultPrevented).toBe(false);
  }
  const sends = () =>
    vi.mocked(invoke).mock.calls.filter(([command]) => command === 'compose_send');
  expect(sends()).toEqual([]);
  await act(async () => {
    enter({});
  });
  expect(sends()).toEqual([
    [
      'compose_send',
      expect.objectContaining({
        message: expect.objectContaining({ threadId: thread.id, prompt: 'A new request' }),
      }),
    ],
  ]);
});

it('renders an answer as its answer card when the question predates the loaded page', async () => {
  const question: Item = {
    id: 'question',
    threadId: 'thread',
    seq: 1,
    kind: 'question',
    state: 'resolved',
    text: '選択してください',
    request: {
      id: 'question',
      question: true,
      questions: [
        {
          id: 'question',
          question: '選択してください',
          answer: { selected: ['第一'], text: '補足' },
        },
      ],
    },
  };
  const answer: Item = {
    id: 'answer',
    threadId: 'thread',
    seq: 102,
    kind: 'user',
    state: 'complete',
    text: 'transport envelope',
    answerTo: 'question',
  };
  const fetch = vi
    .fn()
    .mockResolvedValue({ threadId: 'thread', items: [answer], related: [question], before: 102 });
  const transcripts = createTranscriptCache(fetch);
  await render(makeThread('thread'), transcripts);
  const card = container.querySelector<HTMLElement>('[data-item-id="answer"] .answer-chip')!;
  expect(card.querySelector('.answer-question')!.textContent).toBe('選択してください');
  expect(card.querySelector('.answer-value')!.textContent).toBe('第一 · 補足');
  expect(container.textContent).not.toContain('transport envelope');
  expect(container.querySelector('.message.question')).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(1);
});

it.each([
  { selected: [], text: '追加の説明' },
  { selected: ['第一', '第二'], text: '補足' },
  { selected: [], text: '', skipped: true },
])('renders a resolved answer only as its answer card: %j', async (answer) => {
  const thread = makeThread('thread');
  const question: Item = {
    ...message(thread.id, 1),
    kind: 'question',
    state: 'resolved',
    text: '選択してください',
    request: {
      id: 'item-1',
      question: true,
      questions: [{ id: 'choice', question: '選択してください', answer }],
    },
  };
  const reply: Item = {
    ...message(thread.id, 3),
    kind: 'user',
    answerTo: question.id,
    text: 'transport envelope',
  };
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [question, message(thread.id, 2), reply],
    before: null,
  }));
  await render(thread, transcripts);
  const card = container.querySelector(`[data-item-id="${reply.id}"] .answer-chip`)!;
  const parts = answer.skipped ? ['Skipped'] : [...answer.selected, answer.text].filter(Boolean);
  expect(card.querySelector('.answer-question')!.textContent).toBe(question.text);
  expect(card.querySelector('.answer-value')!.textContent).toBe(parts.join(' · '));
  expect(container.querySelector('.message.question')).toBeNull();
  expect(container.textContent).not.toContain(reply.text);
});

it('collapses errors and recovery prompts without hiding ordinary user messages', async () => {
  const thread = { ...makeThread('thread'), status: 'failed' as const };
  const items: Item[] = [
    {
      ...message(thread.id, 1),
      kind: 'error',
      text: 'messages: HTTP 529: {\n  "type": "error",\n  "error": { "type": "overloaded_error", "message": "Overloaded" }\n}',
    },
    {
      ...message(thread.id, 2),
      kind: 'user',
      text: 'Resume instruction',
      interruptedAt: '2026-10-05T12:00:00Z',
      at: '2026-10-05T12:02:00Z',
      attachments: [{ path: '/tmp/report.txt', name: 'report.txt', mediaType: 'text/plain' }],
    },
    { ...message(thread.id, 3), kind: 'user', text: 'Resume instruction' },
  ];
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items,
    before: null,
  }));
  await render(thread, transcripts);
  // The recovery prompt folds into the span between the error and the next message.
  const span = container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
  expect(span.querySelector('summary')?.textContent).toBe('1 event');
  expect(container.querySelector('.message.recovery')).toBeNull();
  await act(async () => {
    span.open = true;
    span.dispatchEvent(new Event('toggle'));
  });
  const error = container.querySelector<HTMLDetailsElement>('.message.error details')!;
  const recovery = container.querySelector<HTMLDetailsElement>('.message.recovery details')!;
  expect(error.open).toBe(false);
  expect(recovery.open).toBe(false);
  expect(recovery.querySelector('summary')?.textContent).toBe('Resumed after ~2m');
  expect(error.querySelector('.error-headline')?.textContent).toBe(
    'messages: HTTP 529: Overloaded',
  );
  expect(error.querySelector('.error-detail')).toBeNull();
  expect(recovery.querySelector('.markdown')).toBeNull();
  expect(container.querySelector('.message.user .user-text')?.textContent).toBe(
    'Resume instruction',
  );
  await act(async () => {
    error.open = true;
    recovery.open = true;
    error.dispatchEvent(new Event('toggle'));
    recovery.dispatchEvent(new Event('toggle'));
  });
  expect(error.querySelector('.markdown')).toBeNull();
  expect(error.querySelector('.error-detail')?.textContent).toBe(
    [
      'messages: HTTP 529:',
      '{',
      '  "type": "error",',
      '  "error": {',
      '    "type": "overloaded_error",',
      '    "message": "Overloaded"',
      '  }',
      '}',
    ].join('\n'),
  );
  expect(recovery.querySelector('.markdown')?.textContent).toContain(items[1].text);
  expect(recovery.querySelector('.message-attachments .attachment-file-name')?.textContent).toBe(
    'report.txt',
  );
  for (const notice of [error, recovery]) {
    expect(
      notice.parentElement!.querySelector(':scope > .message-meta .copy-message'),
    ).not.toBeNull();
    expect(notice.querySelector('.message-meta')).toBeNull();
  }
  await act(async () => {
    recovery.open = false;
    recovery.dispatchEvent(new Event('toggle'));
    error.querySelector<HTMLButtonElement>('[aria-label="Dismiss error"]')!.click();
  });
  expect(recovery.querySelector('.markdown')).toBeNull();
  expect(recovery.querySelector('.message-attachments')).toBeNull();
  expect(recovery.parentElement!.querySelector('.message-meta')).toBeNull();
  expect(dispatch).toHaveBeenCalledWith({
    action: 'dismiss_error',
    id: thread.id,
    item: items[0].id,
  });
});

it('heads an error with what the service said, ahead of its detail', async () => {
  const thread = { ...makeThread('thread'), status: 'failed' as const };
  const said = 'Capacity is busy; try again shortly.';
  const detail =
    'responses: HTTP 429 Too Many Requests: {"error":{"code":"capacity_busy","message":"Capacity is busy; try again shortly.","retryable":true}} (rate limited for 10m00s, 12 attempts; send the thread a message to retry)';
  const items: Item[] = [{ ...message(thread.id, 1), kind: 'error', text: `${said}\n\n${detail}` }];
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items,
    before: null,
  }));
  await render(thread, transcripts);
  const error = container.querySelector<HTMLDetailsElement>('.message.error details')!;
  expect(error.querySelector('.error-headline')?.textContent).toBe(said);
  await act(async () => {
    error.open = true;
    error.dispatchEvent(new Event('toggle'));
  });
  expect(error.querySelector('.error-detail')?.textContent).toBe(`${said}\n\n${detail}`);
});

it('loads only the preceding pages needed for a saved reading position', async () => {
  const thread = {
    ...makeThread(),
    scroll: 9000,
    scrollAnchor: { id: 'item-42', offset: -10 },
  };
  const fetch = vi.fn((threadId: string, before?: number) =>
    Promise.resolve({
      threadId,
      items: [message(threadId, before ? before - 100 : 242)],
      before: before ? before - 100 : 242,
    }),
  );
  const transcripts = createTranscriptCache(fetch);
  await render(thread, transcripts);
  await act(async () => {
    await transcripts.ensure(thread.id);
  });
  await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(3));
  expect(fetch.mock.calls).toEqual([
    [thread.id, undefined],
    [thread.id, 242],
    [thread.id, 142],
  ]);
  expect(container.querySelector('.messages')?.getAttribute('data-history-loaded')).toBe('true');
  expect(container.querySelector('[data-item-id="item-42"]')).not.toBeNull();
});

it('keeps Jump and Stop controls for a running tool outside the loaded page', async () => {
  vi.stubGlobal(
    'IntersectionObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  const jump = vi.fn();
  const thread = { ...makeThread(), status: 'running' as const, runningTools: ['older-tool'] };
  const tool: Item = {
    ...message(thread.id, 1),
    id: 'older-tool',
    kind: 'tool',
    state: 'running',
    text: 'long operation',
    at: '2026-10-02T14:00:00Z',
    tool: { name: 'bash', arguments: { command: 'sleep 60' } },
  };
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [message(thread.id, 101)],
    before: 101,
  }));
  await render(thread, transcripts, [tool]);
  const count = container.querySelector<HTMLButtonElement>('.running-count')!;
  expect(count.textContent).toContain('1 tool');
  await act(async () => count.click());
  // The call runs inside a folded span: Jump opens it and brings the call into view.
  const span = container.querySelector<HTMLDetailsElement>(
    '.messages .collapsed-updates[data-running-calls~="older-tool"]',
  )!;
  expect(span.open).toBe(false);
  expect(container.querySelector('.messages [data-call-id="older-tool"]')).toBeNull();
  Element.prototype.scrollIntoView = jump;
  try {
    await act(async () =>
      Array.from(document.querySelectorAll<HTMLButtonElement>('.running-popover button'))
        .find((button) => button.textContent === 'Jump')!
        .click(),
    );
    await act(() => vi.waitFor(() => expect(jump).toHaveBeenCalledOnce()));
  } finally {
    delete (Element.prototype as Partial<Element>).scrollIntoView;
  }
  expect(span.open).toBe(true);
  expect(jump.mock.contexts[0]).toBe(
    container.querySelector('.messages [data-call-id="older-tool"]'),
  );
  await act(async () => count.click());
  await act(async () =>
    document
      .querySelector<HTMLButtonElement>('.running-popover button[aria-label^="Stop "]')!
      .click(),
  );
  expect(dispatch).toHaveBeenCalledWith({
    action: 'cancel_tool',
    id: thread.id,
    call: 'older-tool',
  });
  expect(fail).not.toHaveBeenCalled();

  // Leaving the thread, reconnecting while idle, and revisiting triggers a deferred rebuild
  // that must retain the off-page running tool and its Jump/Stop controls.
  await act(async () => root.render(<div />));
  await Promise.resolve();
  transcripts.reread([thread.id]);
  await render(thread, transcripts, [tool]);
  await vi.waitFor(() =>
    expect(container.querySelector<HTMLButtonElement>('.running-count')?.textContent).toContain(
      '1 tool',
    ),
  );
});

it('keeps pending questions and approvals visible outside the loaded page', async () => {
  const thread = makeThread();
  const controls: Item[] = [
    { ...message(thread.id, 1), kind: 'question', state: 'pending' },
    { ...message(thread.id, 2), kind: 'approval', state: 'pending' },
  ];
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [message(thread.id, 100)],
    before: 100,
  }));
  await render(thread, transcripts, controls);
  expect(container.querySelector('.decision-dock .dock-count')?.textContent).toBe('1');
  expect(container.querySelector('.approval-card')).not.toBeNull();
  await act(async () => {
    transcripts.apply({
      kind: 'item',
      threadId: thread.id,
      item: { ...controls[0], state: 'resolved' },
    });
    transcripts.apply({ kind: 'status', threadId: thread.id, status: 'idle' });
  });
  expect(container.querySelector('.decision-dock')).toBeNull();
  expect(container.querySelector('.approval-card')).toBeNull();
});

it('keeps inactive history warm, renders it on return without a fetch, and only requests earlier pages on demand', async () => {
  const a = makeThread('a');
  const b = makeThread('b');
  const response = deferred<TranscriptPage>();
  const fetch = vi.fn((threadId: string, before?: number) => {
    if (threadId === 'b') return response.promise;
    return Promise.resolve({
      threadId,
      items: [message(threadId, before ? 1 : 100)],
      before: before ? null : 100,
    });
  });
  const transcripts = createTranscriptCache(fetch);
  await render(a, transcripts);
  expect(container.querySelectorAll('.message.assistant')).toHaveLength(1);
  await render(b, transcripts);
  expect(transcripts.get('a').items).toHaveLength(1);
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 350));
  });
  expect(container.textContent).toContain('Loading messages');
  await render(a, transcripts);
  expect(container.textContent).not.toContain('Loading messages');
  expect(container.querySelectorAll('.message.assistant')).toHaveLength(1);
  expect(fetch.mock.calls).toEqual([
    ['a', undefined],
    ['b', undefined],
  ]);
  await act(async () => {
    container
      .querySelector('.messages')!
      .dispatchEvent(new WheelEvent('wheel', { deltaY: -100, bubbles: true }));
  });
  expect(container.querySelectorAll('.message.assistant')).toHaveLength(2);
  expect(fetch.mock.calls.at(-1)).toEqual(['a', 100]);
  expect(container.textContent).not.toContain('Load earlier messages');
  await act(async () => {
    response.resolve({ threadId: 'b', items: [message('b', 1)], before: null });
    await response.promise;
  });
  expect(container.querySelectorAll('.message.assistant')).toHaveLength(2);
  expect(fail).not.toHaveBeenCalled();
});

it('prefetches one page on upward approach, coalesces slow requests, and preserves the current reading anchor', async () => {
  transcriptLayout();
  const thread = makeThread();
  const response = deferred<TranscriptPage>();
  const fetch = vi
    .fn()
    .mockResolvedValueOnce({
      threadId: thread.id,
      items: Array.from({ length: 20 }, (_, i) => message(thread.id, i + 100)),
      before: 100,
    })
    .mockImplementation(() => response.promise);
  const transcripts = createTranscriptCache(fetch);
  await render(thread, transcripts);
  expect(fetch).toHaveBeenCalledTimes(1);
  expect(container.querySelectorAll('[data-transcript-history] button')).toHaveLength(0);
  await scrollHistory(800);
  expect(fetch).toHaveBeenCalledTimes(1);
  await scrollHistory(300);
  expect(fetch.mock.calls).toEqual([
    [thread.id, undefined],
    [thread.id, 100],
  ]);
  expect(
    container.querySelector('[data-transcript-history] [role="status"]')?.textContent,
  ).toContain('Loading earlier');
  await scrollHistory(250);
  await scrollHistory(200);
  expect(fetch).toHaveBeenCalledTimes(2);
  const anchor = container.querySelector('[data-item-id="item-102"]')!;
  const offset = anchor.getBoundingClientRect().top;
  await act(async () =>
    response.resolve({
      threadId: thread.id,
      items: Array.from({ length: 20 }, (_, i) => message(thread.id, i + 80)),
      before: 80,
    }),
  );
  expect(anchor.getBoundingClientRect().top).toBe(offset);
  expect(container.querySelector<HTMLElement>('.messages')!.scrollTop).toBe(2200);
  await scrollHistory(2200);
  expect(fetch).toHaveBeenCalledTimes(2);
  expect(container.querySelectorAll('.message.assistant')).toHaveLength(40);
  await render(thread, transcripts);
  expect(fetch).toHaveBeenCalledTimes(2);
});

it('stops automatic requests after an error and retries the same cursor explicitly', async () => {
  transcriptLayout();
  const thread = makeThread();
  const response = deferred<TranscriptPage>();
  const fetch = vi
    .fn()
    .mockResolvedValueOnce({
      threadId: thread.id,
      items: Array.from({ length: 20 }, (_, i) => message(thread.id, i + 100)),
      before: 100,
    })
    .mockImplementationOnce(() => response.promise)
    .mockResolvedValue({
      threadId: thread.id,
      items: [message(thread.id, 99)],
      before: null,
    });
  const transcripts = createTranscriptCache(fetch);
  await render(thread, transcripts);
  await scrollHistory(300);
  await act(async () => response.reject(new Error('History service unavailable')));
  expect(container.querySelector('[role="alert"]')?.textContent).toContain(
    'History service unavailable',
  );
  await scrollHistory(200);
  await scrollHistory(0);
  await act(async () =>
    container
      .querySelector('.messages')!
      .dispatchEvent(new WheelEvent('wheel', { deltaY: -100, bubbles: true })),
  );
  expect(fetch).toHaveBeenCalledTimes(2);
  expect(container.querySelectorAll('.message.assistant')).toHaveLength(20);
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-transcript-history] button')!.click(),
  );
  expect(fetch.mock.calls).toEqual([
    [thread.id, undefined],
    [thread.id, 100],
    [thread.id, 100],
  ]);
  expect(container.querySelector('[role="alert"]')).toBeNull();
  expect(container.querySelectorAll('.message.assistant')).toHaveLength(21);
  await scrollHistory(0);
  expect(fetch).toHaveBeenCalledTimes(3);
});

it('does not drain short pages on mount or completion and accepts upward input at the top', async () => {
  const thread = makeThread();
  const fetch = vi.fn(async (threadId: string, before?: number) => ({
    threadId,
    items: [message(threadId, (before ?? 101) - 1)],
    before: (before ?? 101) - 1,
  }));
  const transcripts = createTranscriptCache(fetch);
  await render(thread, transcripts);
  expect(fetch).toHaveBeenCalledTimes(1);
  await scrollHistory(0);
  expect(fetch).toHaveBeenCalledTimes(1);
  await act(async () =>
    container
      .querySelector('.messages')!
      .dispatchEvent(new WheelEvent('wheel', { deltaY: -100, bubbles: true })),
  );
  expect(fetch).toHaveBeenCalledTimes(2);
  await render(thread, transcripts);
  await scrollHistory(0);
  expect(fetch).toHaveBeenCalledTimes(2);
  await act(async () =>
    container
      .querySelector('.messages')!
      .dispatchEvent(new KeyboardEvent('keydown', { key: 'PageUp', bubbles: true })),
  );
  expect(fetch).toHaveBeenCalledTimes(3);
  expect(transcripts.get(thread.id).items).toHaveLength(3);
});
