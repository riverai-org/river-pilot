// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ThreadChat } from '../src/ThreadChat';
import { loadCompose } from '../src/compose';
import { DaemonCapabilities } from '../src/hooks';
import { outboxSnapshot } from '../src/outbox';
import { rowsStore } from '../src/rows';
import { createTranscriptCache, type TranscriptPage } from '../src/transcripts';
import { defaultConfig, type Item, type Thread } from '../src/types';
import { resetTurnPaging } from '../src/useTurns';

const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
  listeners: new Map<string, Set<(event: { payload: unknown }) => void>>(),
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke: native.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, callback: (event: { payload: unknown }) => void) => {
    let set = native.listeners.get(name);
    if (!set) {
      set = new Set();
      native.listeners.set(name, set);
    }
    set.add(callback);
    return () => {
      set?.delete(callback);
    };
  }),
}));
vi.mock('../src/Markdown', () => ({
  Markdown: ({ text }: { text: string }) => <p>{text}</p>,
}));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  workflow: vi.fn(async () => null),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));

function emitNative(name: string, payload: unknown) {
  for (const listener of native.listeners.get(name) ?? []) listener({ payload });
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}

let container: HTMLDivElement;
let root: Root;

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
  vi.stubGlobal('CSS', { escape: (value: string) => value });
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
  resetTurnPaging();
  container.remove();
  rowsStore.reset({ entries: [], through: 0, generation: 'test' });
  native.listeners.clear();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it('keeps an acknowledged send and Working indicator visible after its user-item row arrives while the first transcript page remains pending', async () => {
  let sentSubmissionId = '';
  native.invoke.mockImplementation(async (command, args) => {
    if (command === 'launch_committed') return true;
    if (command === 'compose_load') return { drafts: [], pending: [], answers: [] };
    if (command === 'compose_save_draft') return null;
    if (command === 'compose_send') {
      const message = args?.message as {
        id: string;
        threadId: string;
        prompt: string;
        skills: unknown[];
        attachments: unknown[];
        delivery: string;
      };
      sentSubmissionId = message.id;
      emitNative('river-pilot-compose', {
        kind: 'outbox',
        pending: [
          {
            id: message.id,
            host: '',
            threadId: message.threadId,
            prompt: message.prompt,
            skills: message.skills,
            attachments: message.attachments,
            delivery: message.delivery,
            createdAt: '2026-12-05T22:45:00Z',
            state: 'delivering',
          },
        ],
        answers: [],
      });
      return null;
    }
    return null;
  });

  await loadCompose();

  // Reopened with a saved scroll anchor so `turnsShown` is `false`: only `items` or `pending`
  // can render messages while `firstPage` remains unresolved.
  const threadId = 'advisor-saved-scroll';
  const baseThread: Thread = {
    id: threadId,
    title: 'Advisor',
    cwd: '/tmp',
    model: '',
    effort: '',
    window: 0,
    contextWindow: null,
    instructions: '',
    placement: 'active',
    hold: '',
    position: 0,
    draft: 'Follow up while page stalls',
    document: '',
    scroll: 120,
    scrollAnchor: { id: 'item-1', offset: 0 },
    status: 'idle',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
  };

  const firstPage = deferred<TranscriptPage>();
  const transcripts = createTranscriptCache(() => firstPage.promise);

  const renderChat = (current: Thread) =>
    act(async () =>
      root.render(
        <ThreadChat
          thread={current}
          transcripts={transcripts}
          controlItems={[]}
          queued={[]}
          detailsError=""
          save={vi.fn(async () => current)}
          fail={vi.fn()}
          fork={vi.fn(async () => {})}
          config={defaultConfig}
          openPalette={vi.fn()}
        />,
      ),
    );

  await renderChat(baseThread);
  expect(transcripts.get(threadId)).toMatchObject({ loaded: false, loading: true });

  // 1. User clicks Send before `firstPage` resolves.
  const sendBtn = container.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!;
  expect(sendBtn.disabled).toBe(false);
  await act(async () => {
    sendBtn.click();
  });
  expect(sentSubmissionId).not.toBe('');
  expect(container.querySelectorAll('.message.user')).toHaveLength(1);
  expect(container.textContent).toContain('Follow up while page stalls');
  expect(container.querySelector('[data-status-current="working"]')).not.toBeNull();

  // 2. Host delivers the outbox acknowledgment AND the committed `user` item row + `running`
  // thread state while `firstPage` is STILL unresolved (`transcripts` buffers the item row).
  const userItem: Item = {
    id: sentSubmissionId,
    threadId,
    kind: 'user',
    state: 'complete',
    text: 'Follow up while page stalls',
    message: { type: 'text', text: 'Follow up while page stalls' },
    seq: 2,
  };
  await act(async () => {
    emitNative('river-pilot-compose', {
      kind: 'delivered',
      id: sentSubmissionId,
      threadId,
    });
    const changes = rowsStore.apply({
      entries: [
        {
          tbl: 'items',
          key: JSON.stringify([threadId, sentSubmissionId]),
          thread: threadId,
          seq: 1,
          row: { id: sentSubmissionId, body: userItem },
        },
      ],
      through: 1,
    });
    transcripts.applyRows(changes);
  });
  await renderChat({ ...baseThread, draft: '', status: 'running' });

  // `transcripts` still buffers the row behind `firstPage` (`loaded === false`), so `outbox`
  // must keep the acknowledged message AND `Working…` visible on screen!
  expect(transcripts.get(threadId)).toMatchObject({ loaded: false, loading: true, items: [] });
  expect(outboxSnapshot(threadId)).toHaveLength(1);
  expect(container.querySelectorAll('.message.user')).toHaveLength(1);
  expect(container.textContent).toContain('Follow up while page stalls');
  expect(container.querySelector('[data-status-current="working"]')).not.toBeNull();

  // 3. Once `firstPage` finally resolves, `transcripts` renders the committed item, `outbox`
  // flushes the deferred receipt, and exactly one copy remains without flicker or duplication.
  const olderItem: Item = {
    id: 'item-1',
    threadId,
    kind: 'assistant',
    state: 'complete',
    text: 'Earlier reply.',
    seq: 1,
  };
  await act(async () => {
    firstPage.resolve({
      threadId,
      items: [olderItem],
      before: null,
    });
    await firstPage.promise;
  });

  expect(transcripts.get(threadId).loaded).toBe(true);
  expect(transcripts.get(threadId).items.map((item) => item.id)).toEqual([
    'item-1',
    sentSubmissionId,
  ]);
  expect(outboxSnapshot(threadId)).toEqual([]);
  expect(container.querySelectorAll('.message.user')).toHaveLength(1);
  expect(container.textContent).toContain('Follow up while page stalls');
});

it('keeps an acknowledged send visible while the first rows of a thread shown from its rows are read', async () => {
  let sentSubmissionId = '';
  const firstRows = deferred<unknown>();
  native.invoke.mockImplementation(async (command, args) => {
    if (command === 'launch_committed') return true;
    if (command === 'compose_load') return { drafts: [], pending: [], answers: [] };
    if (command === 'compose_save_draft') return null;
    if (command === 'pull') return firstRows.promise;
    if (command === 'compose_send') {
      const message = args?.message as {
        id: string;
        threadId: string;
        prompt: string;
        skills: unknown[];
        attachments: unknown[];
        delivery: string;
      };
      sentSubmissionId = message.id;
      emitNative('river-pilot-compose', {
        kind: 'outbox',
        pending: [
          {
            id: message.id,
            host: '',
            threadId: message.threadId,
            prompt: message.prompt,
            skills: message.skills,
            attachments: message.attachments,
            delivery: message.delivery,
            createdAt: '2026-12-05T22:45:00Z',
            state: 'delivering',
          },
        ],
        answers: [],
      });
      return null;
    }
    return null;
  });
  await loadCompose();
  const threadId = 'rows-first-read';
  const baseThread: Thread = {
    id: threadId,
    title: 'Coordinator',
    cwd: '/tmp',
    model: '',
    effort: '',
    window: 0,
    contextWindow: null,
    instructions: '',
    placement: 'active',
    hold: '',
    position: 0,
    draft: 'Sent while the rows load',
    document: '',
    scroll: 0,
    status: 'idle',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
  };
  const transcripts = createTranscriptCache(vi.fn());
  const renderChat = (current: Thread) =>
    act(async () =>
      root.render(
        <DaemonCapabilities value={['pull', 'transcript_rows']}>
          <ThreadChat
            thread={current}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => current)}
            fail={vi.fn()}
            fork={vi.fn(async () => {})}
            config={defaultConfig}
            openPalette={vi.fn()}
          />
        </DaemonCapabilities>,
      ),
    );
  await renderChat(baseThread);
  await act(async () => {
    container.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!.click();
  });
  expect(sentSubmissionId).not.toBe('');

  const userItem: Item = {
    id: sentSubmissionId,
    threadId,
    kind: 'user',
    state: 'complete',
    text: 'Sent while the rows load',
    message: { type: 'text', text: 'Sent while the rows load' },
    seq: 2,
  };
  await act(async () => {
    emitNative('river-pilot-compose', { kind: 'delivered', id: sentSubmissionId, threadId });
    const changes = rowsStore.apply({
      entries: [
        {
          tbl: 'items',
          key: JSON.stringify([threadId, sentSubmissionId]),
          thread: threadId,
          seq: 1,
          row: { id: sentSubmissionId, body: userItem },
        },
      ],
      through: 1,
    });
    transcripts.applyRows(changes);
  });
  await renderChat({ ...baseThread, draft: '', status: 'running' });
  // The rows are not read yet, so the transcript shows nothing of its own:
  // the send is the only copy on screen.
  expect(outboxSnapshot(threadId)).toHaveLength(1);
  expect(container.querySelectorAll('.message.user')).toHaveLength(1);

  await act(async () => {
    firstRows.resolve({
      entries: [
        {
          seq: 1,
          tbl: 'turns',
          key: JSON.stringify([threadId, 2]),
          row: {
            thread_id: threadId,
            seq: 2,
            through: 2,
            items: 1,
            shown: 1,
            body: { entries: [{ ...userItem, threadId: undefined }] },
          },
        },
      ],
      before: null,
      related: [],
    });
    await firstRows.promise;
  });
  expect(outboxSnapshot(threadId)).toEqual([]);
  expect(container.querySelectorAll('.message.user')).toHaveLength(1);
  expect(container.textContent).toContain('Sent while the rows load');
});
