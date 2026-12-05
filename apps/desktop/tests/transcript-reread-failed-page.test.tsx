// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ThreadChat } from '../src/ThreadChat';
import { createTranscriptCache, type TranscriptPage } from '../src/transcripts';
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

async function render(fetchPage: (threadId: string) => Promise<TranscriptPage>) {
  const transcripts = createTranscriptCache(fetchPage);
  await act(async () =>
    root.render(
      <ThreadChat
        thread={thread}
        transcripts={transcripts}
        controlItems={[]}
        queued={[]}
        detailsError=""
        save={vi.fn(async () => thread)}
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
  it(`a first page lost to a data drop loads again on ${path}, and Send is no longer held`, async () => {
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
    expect(sendButton().disabled).toBe(true);

    await reconnect(transcripts);
    expect(fetchPage).toHaveBeenCalledTimes(2);
    expect(transcripts.get(thread.id)).toMatchObject({ loaded: true });
    expect(sendButton().disabled).toBe(false);
  });

  it(`a first page that hung until the drop loads again on ${path}`, async () => {
    const hung = deferred<TranscriptPage>();
    const fetchPage = vi
      .fn<(threadId: string) => Promise<TranscriptPage>>()
      .mockImplementationOnce(() => hung.promise)
      .mockImplementation(async (threadId) => page(threadId));
    const transcripts = await render(fetchPage);
    expect(sendButton().disabled).toBe(true);

    // The data connection drops: the link client fails the bulk wait at once.
    await act(async () => hung.reject(dropped));
    await flush();
    expect(sendButton().disabled).toBe(true);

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
