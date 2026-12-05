// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { listen } from '@tauri-apps/api/event';
import { ThreadChat } from '../src/ThreadChat';
import { followOutbox, type StoredSend } from '../src/outbox';
import { rowsStore } from '../src/rows';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type Item, type QueuedMessage, type Thread } from '../src/types';

vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));

type Handler = (event: { payload: unknown }) => void;
const handlers = new Map<string, Handler>();
const publish = (payload: unknown) => handlers.get('river-pilot-compose')!({ payload });
let seq = 0;
let container: HTMLDivElement;
let root: Root;
let style: HTMLStyleElement;

beforeEach(async () => {
  vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout'] });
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
  vi.mocked(listen).mockImplementation(async (event, handler) => {
    handlers.set(event, handler as Handler);
    return () => {};
  });
  await followOutbox();
  style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  style.remove();
  vi.useRealTimers();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

function thread(status: Thread['status']): Thread {
  return {
    id: crypto.randomUUID(),
    title: 'Chat',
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

/** A chat on `items`, with helpers to drive a send through the outbox, the host's queue and the transcript. */
async function chat(start: Thread, items: Item[]) {
  const transcripts = createTranscriptCache(async () => ({
    threadId: start.id,
    items,
    before: null,
  }));
  await transcripts.ensure(start.id);
  let status = start.status;
  let queued: QueuedMessage[] = [];
  const render = () =>
    act(async () =>
      root.render(
        <ThreadChat
          thread={{ ...start, status }}
          transcripts={transcripts}
          controlItems={[]}
          queued={queued}
          detailsError=""
          save={vi.fn(async () => start)}
          fail={vi.fn()}
          config={defaultConfig}
          openPalette={vi.fn()}
        />,
      ),
    );
  const stored = (id: string, prompt: string, createdAt: string): StoredSend => ({
    id,
    host: 'vm',
    threadId: start.id,
    prompt,
    skills: [],
    attachments: [],
    delivery: 'steer',
    createdAt,
    state: 'delivering',
  });
  await render();
  return {
    stored,
    outbox: (pending: StoredSend[]) => act(async () => publish({ kind: 'outbox', pending })),
    delivered: async (id: string) => {
      await act(async () => publish({ kind: 'delivered', id, threadId: start.id }));
    },
    queue: (next: QueuedMessage[]) => {
      seq += 1;
      rowsStore.apply({
        entries: next.map((message) => ({
          tbl: 'queued_messages',
          key: message.id,
          thread: start.id,
          seq,
          row: { id: message.id, thread_id: start.id, body: message },
        })),
        through: seq,
      });
      queued = next;
      return render();
    },
    commit: (item: Item) =>
      act(async () => transcripts.apply({ kind: 'item', threadId: start.id, item })),
    status: (next: Thread['status']) => {
      status = next;
      return render();
    },
  };
}

const hostRow = (send: StoredSend, state: QueuedMessage['state'] = 'queued'): QueuedMessage => ({
  id: send.id,
  threadId: send.threadId,
  prompt: send.prompt,
  skills: [],
  attachments: [],
  state,
  steer: true,
});
const userItem = (send: StoredSend, at: string): Item => ({
  id: send.id,
  threadId: send.threadId,
  kind: 'user',
  state: 'complete',
  text: send.prompt,
  at,
});

it('keeps a sent message in one transcript row, with the same spacing, from send through the first reply text', async () => {
  const start = thread('idle');
  const view = await chat(start, [
    {
      id: 'reply',
      threadId: start.id,
      kind: 'assistant',
      state: 'complete',
      text: 'The branch is ready.',
      at: '2026-11-02T20:28:00.000Z',
    },
  ]);
  const send = view.stored(
    crypto.randomUUID(),
    'run the release checks',
    '2026-11-02T20:29:00.000Z',
  );
  const shown: { node: Element | null; parent?: string; marginTop?: string }[] = [];
  const observe = () => {
    const node = container.querySelector(`.message.user[data-item-id="${send.id}"]`);
    shown.push({
      node,
      parent: node?.parentElement?.className,
      marginTop: node ? getComputedStyle(node).marginTop : undefined,
    });
  };

  await view.outbox([send]);
  observe();
  await view.delivered(send.id);
  await view.outbox([]);
  observe();
  await view.queue([hostRow(send)]);
  observe();
  await view.queue([hostRow(send, 'sending')]);
  observe();
  await view.commit(userItem(send, '2026-11-02T20:29:01.000Z'));
  observe();
  await view.queue([]);
  observe();
  await view.status('running');
  observe();
  await view.commit({
    id: 'answer',
    threadId: start.id,
    kind: 'assistant',
    state: 'running',
    text: 'Running the checks',
    at: '2026-11-02T20:29:02.000Z',
  });
  observe();

  const [first] = shown;
  expect(first.node).not.toBeNull();
  expect(first.parent).toBe('messages-content');
  expect(first.marginTop).toBe('6px');
  for (const step of shown) {
    expect(step.node).toBe(first.node);
    expect(step).toEqual(first);
  }
});

it('settles the work above a sent message when it is sent, not when the host takes it', async () => {
  const start = thread('running');
  const view = await chat(start, [
    {
      id: 'ask',
      threadId: start.id,
      kind: 'user',
      state: 'complete',
      text: 'check the build',
      at: '2026-11-02T20:27:00.000Z',
    },
    {
      id: 'note',
      threadId: start.id,
      kind: 'assistant',
      state: 'complete',
      text: 'Checking.',
      at: '2026-11-02T20:28:00.000Z',
    },
    {
      id: 'build',
      threadId: start.id,
      kind: 'tool',
      state: 'complete',
      text: 'ok',
      tool: { name: 'bash', arguments: { command: 'make' } },
      at: '2026-11-02T20:28:30.000Z',
    },
  ]);
  const work = () => container.querySelector<HTMLElement>('.collapsed-updates');
  expect(work()?.dataset.active).toBe('true');
  const send = view.stored(crypto.randomUUID(), 'also run the linter', '2026-11-02T20:29:00.000Z');
  const shown: { work: Element | null; active?: string; node: Element | null }[] = [];
  const observe = () =>
    shown.push({
      work: work(),
      active: work()?.dataset.active,
      node: container.querySelector(`.message.user[data-item-id="${send.id}"]`),
    });

  await view.outbox([send]);
  observe();
  await view.delivered(send.id);
  await view.outbox([]);
  await view.queue([hostRow(send, 'sending')]);
  observe();
  await view.commit(userItem(send, '2026-11-02T20:29:01.000Z'));
  await view.queue([]);
  observe();

  const [first] = shown;
  expect(first.node).not.toBeNull();
  expect(first.active).toBeUndefined();
  for (const step of shown) expect(step).toEqual(first);
});

it('keeps a failed send above a later one when the later one reaches the transcript', async () => {
  const start = thread('idle');
  const view = await chat(start, []);
  const failed = {
    ...view.stored(crypto.randomUUID(), 'first try', '2026-11-02T20:29:00.000Z'),
    state: 'failed' as const,
    failed: 'thread is busy',
  };
  const later = view.stored(crypto.randomUUID(), 'second try', '2026-11-02T20:29:05.000Z');
  const order = () =>
    [
      ...container.querySelectorAll(
        '.messages-content .message.user, .messages-content .pending-send-error',
      ),
    ].map((node) => (node.matches('.message.user') ? node.getAttribute('data-item-id') : 'error'));

  const steps: (string | null)[][] = [];
  await view.outbox([failed, later]);
  steps.push(order());
  await view.queue([hostRow(later)]);
  steps.push(order());
  await view.delivered(later.id);
  await view.outbox([failed]);
  steps.push(order());
  await view.queue([hostRow(later, 'sending')]);
  steps.push(order());
  await view.commit(userItem(later, '2026-11-02T20:29:06.000Z'));
  steps.push(order());
  await view.queue([]);
  steps.push(order());

  expect(steps[0]).toEqual([failed.id, 'error', later.id]);
  for (const step of steps) expect(step).toEqual(steps[0]);
});
