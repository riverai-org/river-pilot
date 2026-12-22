// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ThreadChat } from '../src/ThreadChat';
import { createTranscriptCache, rereadStale, type TranscriptPage } from '../src/transcripts';
import { defaultConfig, type Thread } from '../src/types';

vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('../src/Markdown', () => ({
  Markdown: ({ text }: { text: string }) => <p>{text}</p>,
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  workflow: vi.fn(async () => null),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));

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
  container.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

const thread: Thread = {
  id: 'worker',
  title: 'Worker',
  cwd: '/tmp',
  model: '',
  effort: '',
  window: 0,
  contextWindow: null,
  instructions: '',
  placement: 'active',
  hold: '',
  position: 0,
  draft: 'Ship it',
  document: '',
  scroll: 0,
  status: 'idle',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: null,
};

const page = (threadId: string): TranscriptPage => ({
  threadId,
  items: [{ id: 'reply-0', threadId, kind: 'assistant', state: 'complete', text: 'Hi.', seq: 1 }],
  before: null,
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}

async function render(
  fetchPage: (threadId: string) => Promise<TranscriptPage>,
  shown: Thread = thread,
) {
  const transcripts = createTranscriptCache(fetchPage);
  await act(async () =>
    root.render(
      <ThreadChat
        thread={shown}
        transcripts={transcripts}
        controlItems={[]}
        queued={[]}
        detailsError=""
        save={vi.fn(async () => shown)}
        fail={fail}
        fork={vi.fn(async () => {})}
        config={defaultConfig}
        openPalette={vi.fn()}
      />,
    ),
  );
  return transcripts;
}

const sendButton = () => container.querySelector<HTMLButtonElement>('button.send')!;
const flush = () => act(async () => new Promise((resolve) => setTimeout(resolve, 0)));
type Cache = ReturnType<typeof createTranscriptCache>;
/** What App does when the data connection reopens (`river-pilot-resync`, then `recoverMissed`): it reads every cached transcript again. */
const resync = async (transcripts: Cache) => {
  await act(async () => transcripts.reread());
  await flush();
};
/** What App does when a peer syncs: it reads that peer's threads again. */
const peerSync = async (transcripts: Cache) => {
  await act(async () => transcripts.reread([thread.id]));
  await flush();
};
const dropped = '[link] The data connection to vm dropped';

for (const [path, reconnect] of [
  ['the data connection reopening', resync],
  ['a peer syncing', peerSync],
] as const) {
  it(`a first page lost to a data drop loads again on ${path}, and Send is never held by history loading`, async () => {
    const fetchPage = vi
      .fn<(threadId: string) => Promise<TranscriptPage>>()
      // What the link client answers a bulk wait when the data connection drops.
      .mockRejectedValueOnce(dropped)
      .mockImplementation(async (threadId) => page(threadId));
    const transcripts = await render(fetchPage);
    await flush();
    expect(fetchPage).toHaveBeenCalledTimes(1);
    expect(transcripts.get(thread.id)).toMatchObject({ loaded: false, loading: false });
    expect(container.textContent).toContain('Could not load messages');
    expect(sendButton().disabled).toBe(false);

    await reconnect(transcripts);
    expect(fetchPage).toHaveBeenCalledTimes(2);
    expect(transcripts.get(thread.id)).toMatchObject({ loaded: true });
    expect(sendButton().disabled).toBe(false);
  });

  it(`a first page that hung until the drop loads again on ${path} without disabling Send`, async () => {
    const hung = deferred<TranscriptPage>();
    const fetchPage = vi
      .fn<(threadId: string) => Promise<TranscriptPage>>()
      .mockImplementationOnce(() => hung.promise)
      .mockImplementation(async (threadId) => page(threadId));
    const transcripts = await render(fetchPage);
    expect(sendButton().disabled).toBe(false);

    // The data connection drops: the link client fails the bulk wait at once.
    await act(async () => hung.reject(dropped));
    await flush();
    expect(sendButton().disabled).toBe(false);

    await reconnect(transcripts);
    expect(fetchPage).toHaveBeenCalledTimes(2);
    expect(sendButton().disabled).toBe(false);
  });
}

it('a reread asked for while the first page hangs reads once more after it settles', async () => {
  const hung = deferred<TranscriptPage>();
  const fetchPage = vi
    .fn<(threadId: string) => Promise<TranscriptPage>>()
    .mockImplementationOnce(() => hung.promise)
    .mockImplementation(async (threadId) => page(threadId));
  const transcripts = await render(fetchPage);
  await resync(transcripts); // marks the request in flight to read again
  await act(async () => hung.reject(dropped));
  await flush();
  expect(fetchPage).toHaveBeenCalledTimes(2);
  expect(sendButton().disabled).toBe(false);
});

it('a reread leaves a transcript that never started loading alone', async () => {
  const fetchPage = vi.fn(async (threadId: string) => page(threadId));
  const transcripts = createTranscriptCache(fetchPage);
  transcripts.reread(['never-opened']);
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(fetchPage).not.toHaveBeenCalled();
});

it('reconciles composer busy state and keeps Send enabled immediately when the daemon restarts mid-turn while transcript_page is held', async () => {
  const { invoke } = await import('@tauri-apps/api/core');
  const postRestartPage = deferred<TranscriptPage>();
  const fetchPage = vi
    .fn<(threadId: string) => Promise<TranscriptPage>>()
    .mockImplementationOnce(async (threadId) => page(threadId))
    .mockImplementationOnce(() => postRestartPage.promise);
  const transcripts = createTranscriptCache(fetchPage);

  // 1. Thread is mid-turn (`status: 'running'`): Stop button is shown.
  const runningThread: Thread = { ...thread, status: 'running', draft: '' };
  await act(async () =>
    root.render(
      <ThreadChat
        thread={runningThread}
        transcripts={transcripts}
        controlItems={[]}
        queued={[]}
        detailsError=""
        save={vi.fn(async () => runningThread)}
        fail={fail}
        fork={vi.fn(async () => {})}
        config={defaultConfig}
        openPalette={vi.fn()}
      />,
    ),
  );
  await flush();
  expect(container.querySelector('button[aria-label="Stop"]')).not.toBeNull();

  // 2. Daemon restarts mid-turn: store resets (`transcripts.reset()`), daemon reports the
  // thread is now `status: 'idle'` (`activeTurn: false`), while `transcript_page` is held
  // behind post-restart bulk sync (`postRestartPage.promise` unresolved).
  await act(async () => transcripts.reset());
  const idleAfterRestart: Thread = { ...thread, status: 'idle', draft: '' };
  await act(async () =>
    root.render(
      <ThreadChat
        thread={idleAfterRestart}
        transcripts={transcripts}
        controlItems={[]}
        queued={[]}
        detailsError=""
        save={vi.fn(async () => idleAfterRestart)}
        fail={fail}
        fork={vi.fn(async () => {})}
        config={defaultConfig}
        openPalette={vi.fn()}
      />,
    ),
  );
  await flush();

  expect(fetchPage).toHaveBeenCalledTimes(2);
  expect(container.textContent).toContain('Hi.');
  expect(container.querySelector('button[aria-label="Stop"]')).toBeNull();

  // 3. Entering text in the prompt immediately enables Send and dispatches `compose_send`
  // even while `transcript_page` is still held pending!
  const input = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
    setter.call(input, 'ping after daemon restart');
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  expect(sendButton().disabled).toBe(false);

  await act(async () => {
    sendButton().click();
  });
  await flush();
  expect(vi.mocked(invoke)).toHaveBeenCalledWith(
    'compose_send',
    expect.objectContaining({
      message: expect.objectContaining({
        threadId: thread.id,
        prompt: 'ping after daemon restart',
      }),
    }),
  );

  await act(async () => postRestartPage.resolve(page(thread.id)));
  await flush();
  expect(transcripts.get(thread.id).loaded).toBe(true);
});

const forkedFrom = { threadId: 'parent', eventSeq: 1 };
for (const [name, open] of [
  ['idle', { status: 'idle' }],
  ['running', { status: 'running' }],
  ['idle forked', { status: 'idle', forkedFrom }],
] as [string, Partial<Thread>][])
  for (const [cause, readAgain] of [
    [
      'its host marks its page stale',
      (cache: Cache, shown: Thread) =>
        rereadStale(cache, [shown], { threads: [shown.id], inherited: [] }),
    ],
    [
      'an older daemon marks its page stale without saying why',
      (cache: Cache, shown: Thread) => rereadStale(cache, [shown], { threads: [shown.id] }),
    ],
    ['the store is replaced', (cache: Cache) => cache.reset()],
  ] as [string, (cache: Cache, shown: Thread) => void][])
    it(`an open ${name} thread stays on screen when ${cause}, until the new page lands`, async () => {
      const lost = deferred<TranscriptPage>();
      const fetchPage = vi
        .fn<(threadId: string) => Promise<TranscriptPage>>()
        .mockImplementationOnce(async (threadId) => page(threadId))
        .mockImplementationOnce(() => lost.promise)
        .mockImplementation(async (threadId) => ({
          ...page(threadId),
          items: [{ ...page(threadId).items[0], text: 'Hi again.' }],
        }));
      const shown: Thread = { ...thread, id: `${name} ${cause}`, draft: '', ...open };
      const transcripts = await render(fetchPage, shown);
      await flush();
      const stays = () => {
        expect(container.querySelector('.thread-starters')).toBeNull();
        expect(container.textContent).toContain('Hi.');
      };
      stays();

      await act(async () => readAgain(transcripts, shown));
      await flush();
      expect(fetchPage).toHaveBeenCalledTimes(2);
      stays();

      await act(async () => lost.reject(dropped));
      await flush();
      stays();

      await resync(transcripts);
      expect(fetchPage).toHaveBeenCalledTimes(3);
      expect(container.textContent).toContain('Hi again.');
    });

for (const [name, own] of [
  ['its own messages', true],
  ['the message list, never the starter card,', false],
] as const)
  it(`a fork whose parent is restricted drops the parent's messages at once and keeps ${name} though the reread fails`, async () => {
    const lost = deferred<TranscriptPage>();
    const fetchPage = vi
      .fn<(threadId: string) => Promise<TranscriptPage>>()
      .mockImplementationOnce(async (threadId) => ({
        ...page(threadId),
        items: [
          { ...page(threadId).items[0], id: 'parent', text: 'Secret.', originThreadId: 'parent' },
          ...(own ? [{ ...page(threadId).items[0], seq: 2 }] : []),
        ],
      }))
      .mockImplementationOnce(() => lost.promise);
    const shown: Thread = { ...thread, id: `restricted ${own}`, draft: '', forkedFrom };
    const transcripts = await render(fetchPage, shown);
    await flush();
    expect(container.textContent).toContain('Secret.');

    const settled = () => {
      expect(container.textContent).not.toContain('Secret.');
      expect(container.textContent?.includes('Hi.')).toBe(own);
      expect(container.querySelector('.thread-starters')).toBeNull();
    };
    await act(async () =>
      rereadStale(transcripts, [shown], { threads: [shown.id], inherited: [shown.id] }),
    );
    settled();
    await act(async () => lost.reject(dropped));
    await flush();
    settled();
    expect(container.textContent).toContain('Could not load messages');
  });
