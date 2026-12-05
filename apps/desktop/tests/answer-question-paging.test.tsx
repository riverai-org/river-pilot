// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ThreadChat } from '../src/ThreadChat';
import { createTranscriptCache } from '../src/transcripts';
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

beforeEach(() => {
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  Element.prototype.scrollIntoView = vi.fn();
});
afterEach(() => {
  delete (Element.prototype as Partial<Element>).scrollIntoView;
});

it('pages through two older pages and focuses the question and answer', async () => {
  transcriptLayout();
  const thread = { ...makeThread(), status: 'running' as const };
  const question: Item = { ...message(thread.id, 1), kind: 'user', text: 'What happened?' };
  const answer: Item = { ...message(thread.id, 105), notification: true, answers: question.id };
  const fetch = vi.fn(async (threadId: string, before?: number) => ({
    threadId,
    items:
      before === undefined
        ? [message(threadId, 103), answer]
        : before === 100
          ? [message(threadId, 50)]
          : [question],
    before: before === undefined ? 100 : before === 100 ? 50 : null,
  }));
  const transcripts = createTranscriptCache(fetch);
  await render(thread, transcripts);
  const quote = container.querySelector<HTMLButtonElement>('.answer-quote')!;
  expect(quote.textContent).toContain('Show question');
  await act(async () => quote.click());
  expect(fetch.mock.calls).toEqual([
    [thread.id, undefined],
    [thread.id, 100],
    [thread.id, 50],
  ]);
  const row = container.querySelector<HTMLElement>(`[data-item-id="${question.id}"]`)!;
  expect(row.classList.contains('search-revealed')).toBe(true);
  expect(document.activeElement).toBe(row);
  await act(async () => row.querySelector<HTMLButtonElement>('.answered-link')!.click());
  expect(document.activeElement).toBe(container.querySelector(`[data-item-id="${answer.id}"]`));
  expect(fail).not.toHaveBeenCalled();
});

it('keeps the question in view after retrying a page that failed to load', async () => {
  transcriptLayout();
  const thread = makeThread();
  const question: Item = { ...message(thread.id, 1), kind: 'user', text: 'Question' };
  const answer: Item = { ...message(thread.id, 120), notification: true, answers: question.id };
  // More than a screen of newer messages, so the question is out of view at the latest.
  const newer = Array.from({ length: 8 }, (_, index) => message(thread.id, 110 + index));
  let fails = true;
  const fetch = vi.fn(async (threadId: string, before?: number) => {
    if (before !== undefined && fails) throw new Error('temporary page failure');
    return {
      threadId,
      items: before === undefined ? [...newer, answer] : [question],
      before: before === undefined ? 100 : null,
    };
  });
  const transcripts = createTranscriptCache(fetch);
  await render(thread, transcripts);
  await act(async () => container.querySelector<HTMLButtonElement>('.answer-quote')!.click());
  expect(transcripts.get(thread.id).error).toContain('temporary page failure');
  fails = false;
  const retry = [...container.querySelectorAll<HTMLButtonElement>('button')].find(
    (button) => button.textContent === 'Retry loading messages',
  )!;
  await act(async () => retry.click());
  expect(transcripts.get(thread.id).error).toBeUndefined();
  const row = container.querySelector<HTMLElement>(`[data-item-id="${question.id}"]`)!;
  expect(document.activeElement).toBe(row);
  // Restoring the position from before the retry would leave it above the view.
  const shown = row.getBoundingClientRect();
  expect(shown.bottom).toBeGreaterThan(0);
  expect(shown.top).toBeLessThan(400);
});

it('keeps a revealed question visible when ordinary older-page loading was already in flight', async () => {
  transcriptLayout();
  const thread = makeThread();
  const question: Item = { ...message(thread.id, 1), kind: 'user', text: 'Question' };
  const answer: Item = { ...message(thread.id, 120), notification: true, answers: question.id };
  const newer = Array.from({ length: 8 }, (_, index) => message(thread.id, 110 + index));
  let resolveOlder!: (value: { threadId: string; items: Item[]; before: number | null }) => void;
  const older = new Promise<{ threadId: string; items: Item[]; before: number | null }>(
    (resolve) => {
      resolveOlder = resolve;
    },
  );
  const fetch = vi.fn(async (threadId: string, before?: number) =>
    before === undefined ? { threadId, items: [...newer, answer], before: 100 } : older,
  );
  const transcripts = createTranscriptCache(fetch);
  await render(thread, transcripts);
  const viewport = container.querySelector<HTMLElement>('.messages')!;
  viewport.style.padding = '0px';
  // Scrolling toward history starts an ordinary page load, without a reveal.
  await act(async () => {
    viewport.scrollTop = 390;
    viewport.dispatchEvent(new Event('scroll', { bubbles: true }));
  });
  expect(fetch.mock.calls).toEqual([
    [thread.id, undefined],
    [thread.id, 100],
  ]);
  expect(transcripts.get(thread.id).loading).toBe(true);
  // While it is pending, return to the answer and explicitly ask for its question.
  await act(async () => {
    viewport.scrollTop = viewport.scrollHeight - viewport.clientHeight;
    viewport.dispatchEvent(new Event('scroll', { bubbles: true }));
    container.querySelector<HTMLButtonElement>('.answer-quote')!.click();
  });
  await act(async () => {
    resolveOlder({ threadId: thread.id, items: [question], before: null });
    await older;
  });
  const row = container.querySelector<HTMLElement>(`[data-item-id="${question.id}"]`)!;
  expect(document.activeElement).toBe(row);
  const shown = row.getBoundingClientRect();
  expect(shown.bottom).toBeGreaterThan(0);
  expect(shown.top).toBeLessThan(400);
});
