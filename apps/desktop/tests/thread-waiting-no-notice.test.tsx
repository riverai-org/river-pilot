// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { OpenThread, ThreadTitles } from '../src/hooks';
import { ThreadChat } from '../src/ThreadChat';
import { followOutbox } from '../src/outbox';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type OutstandingRequest, type Thread } from '../src/types';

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
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));

let container: HTMLDivElement;
let root: Root;

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('localStorage', { getItem: () => null, setItem() {}, removeItem() {} });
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
  await followOutbox();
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

it('shows no notice strip over a thread waiting on other threads', async () => {
  const thread: Thread = {
    id: 'caller',
    title: 'Caller',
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
    status: 'delegating',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
  };
  const request = (threadId: string): OutstandingRequest => ({
    id: `request-${threadId}`,
    callerId: thread.id,
    threadId,
    state: 'active',
    summary: '',
  });
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [],
    before: null,
  }));
  await transcripts.ensure(thread.id);
  await act(async () =>
    root.render(
      <OpenThread.Provider value={vi.fn()}>
        <ThreadTitles.Provider value={{ tables: 'Tables', docs: 'Docs' }}>
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={[]}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={vi.fn()}
            config={defaultConfig}
            openPalette={vi.fn()}
            outstandingRequests={[request('tables'), request('docs')]}
          />
        </ThreadTitles.Provider>
      </OpenThread.Provider>,
    ),
  );
  expect(container.querySelector('.messages')).not.toBeNull();
  expect(container.querySelector('.thread-notice')).toBeNull();
});
