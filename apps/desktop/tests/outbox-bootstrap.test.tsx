// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { act as appAction, backend, workflow } from '../src/api';
import { followOutbox, outboxSnapshot } from '../src/outbox';
import { defaultConfig, type QueuedMessage, type Thread } from '../src/types';

// A window that bootstraps while it holds a message delivered to a linked
// host's thread: the snapshot's form of that thread's queue is the one the
// window keeps showing until the message's item arrives.

const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
  listeners: new Map<string, Set<(event: { payload: unknown }) => void>>(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: native.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, callback: (event: { payload: unknown }) => void) => {
    const callbacks = native.listeners.get(name) ?? new Set();
    native.listeners.set(name, callbacks.add(callback));
    return () => callbacks.delete(callback);
  }),
  emit: vi.fn(async () => {}),
}));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({}) }));
vi.mock('@tauri-apps/api/webview', () => ({
  getCurrentWebview: () => ({ setZoom: vi.fn(async () => {}) }),
}));
vi.mock('../src/windowWatch', () => ({ watchWindowFit: () => () => {} }));
vi.mock('../src/fullScreenPreference', () => ({ applyFullScreenPreference: async () => {} }));
vi.mock('../src/api', () => ({
  act: vi.fn(),
  backend: vi.fn(),
  saveThread: vi.fn(async () => ({})),
  workflow: vi.fn(),
}));
vi.mock('../src/ThreadHeader', () => ({
  ThreadHeader: () => null,
  useDetails: () => ({ details: undefined, error: '' }),
  prefetchDetails: async () => {},
}));
vi.mock('../src/RecordPane', () => ({ RecordPane: () => null }));
vi.mock('../src/Activity', () => ({ Activity: () => null }));
vi.mock('../src/StatusBar', () => ({ StatusBar: () => null }));
vi.mock('../src/Toast', () => ({ Toast: () => null }));
vi.mock('../src/AppliedThemeMode', () => ({ AppliedThemeMode: () => null }));
vi.mock('../src/ChatgptControls', () => ({
  useChatgptOffered: () => false,
  useChatgpt: () => ({
    status: { signedIn: false, ready: false },
    phase: null,
    error: '',
    act: vi.fn(),
  }),
}));
vi.mock('../src/UpdateControls', () => ({
  useUpdates: () => ({ status: null, open: false }),
  UpdateDialog: () => null,
}));

/** Calls every listener of event `name`, as Tauri does. */
const emitNative = (name: string, payload: unknown) => {
  for (const callback of native.listeners.get(name) ?? []) callback({ payload });
};

let container: HTMLDivElement;
let root: Root;
/** The queue rows the next snapshot lists, and what holds its reply back. */
let snapshotQueued: QueuedMessage[];
let snapshotGate: Promise<void> | undefined;

const peerThread: Thread = {
  id: 'peer-thread',
  title: 'On the linked host',
  cwd: '/tmp/project',
  model: '',
  effort: '',
  window: 0,
  contextWindow: null,
  instructions: '',
  placement: 'active',
  hold: '',
  position: 1,
  draft: '',
  document: '',
  scroll: 0,
  status: 'running',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: null,
  host: 'peer-host',
};

const sentText = 'as the window sent it';
/** Each test's own message: the outbox's state outlives a test. */
let id: string;
let listed: QueuedMessage;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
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
  id = crypto.randomUUID();
  listed = {
    id,
    threadId: peerThread.id,
    prompt: 'edited while the window was away',
    skills: [],
    attachments: [],
    state: 'sending',
  };
  snapshotQueued = [listed];
  snapshotGate = undefined;
  vi.mocked(workflow).mockImplementation(async () => ({ prs: [] }));
  vi.mocked(appAction).mockImplementation(() => new Promise(() => {}));
  vi.mocked(backend).mockImplementation(async () => ({ docs: [], skills: [], invalidSkills: [] }));
  native.invoke.mockImplementation(async (command, args) => {
    if (command === 'rows') return { entries: [], through: 0 };
    if (command === 'views') return { outstandingRequests: [], closable: [] };
    if (command === 'snapshot') {
      const queued = snapshotQueued;
      await snapshotGate;
      return {
        threads: [peerThread],
        queued,
        warps: [],
        welcome: { threadId: null, dismissed: true },
        config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
        configPath: '/tmp/config.toml',
        home: '/tmp',
        project: null,
        launchThreads: null,
        error: null,
      };
    }
    if (command === 'transcript_page') return { threadId: args?.threadId, items: [], before: null };
    if (
      [
        'frontend_loaded',
        'attach_sync_progress',
        'attach_resumed',
        'attach_badge',
        'set_tray_state',
        'tail_from',
        'attach_host',
        'compose_save_draft',
      ].includes(command)
    )
      return;
    throw new Error(`Unexpected IPC command: ${command}`);
  });
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  native.listeners.clear();
  localStorage.clear();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

const compose = (payload: unknown) => act(async () => emitNative('river-pilot-compose', payload));
const pending = () => ({
  id,
  host: 'vm',
  threadId: peerThread.id,
  prompt: sentText,
  skills: [],
  attachments: [],
  delivery: 'queue',
  createdAt: '2026-11-25T12:00:00.000Z',
  state: 'delivering',
});
const delivered = async () => {
  await compose({ kind: 'delivered', id, threadId: peerThread.id });
  await compose({ kind: 'outbox', pending: [] });
};

it.each(['before', 'after'] as const)(
  "keeps a peer's snapshot's form of a message delivered %s the bootstrap, through its queue row going",
  async (when) => {
    await followOutbox();
    await compose({ kind: 'outbox', pending: [pending()] });
    if (when === 'before') await delivered();
    await act(async () => root.render(<App />));
    await vi.waitFor(() => expect(native.invoke).toHaveBeenCalledWith('snapshot'));
    if (when === 'after') await delivered();
    // The host took it off its queue as it handed it to the agent; its item
    // is still on its way.
    await vi.waitFor(async () => {
      await act(async () =>
        emitNative('river-pilot-event', { kind: 'queue', threadId: peerThread.id, queued: [] }),
      );
      const shown = outboxSnapshot(peerThread.id).find((send) => send.item.id === id);
      expect([shown?.item.text, shown?.delivery, shown?.state]).toEqual([
        listed.prompt,
        'steer',
        'delivered',
      ]);
    });
  },
);

const newerText = 'edited again while the snapshot was read';
const peerQueue = (queued: QueuedMessage[]) =>
  act(async () => emitNative('river-pilot-event', { kind: 'queue', threadId: peerThread.id, queued }));

it.each([
  ['the row goes while the snapshot is read', false],
  ['a newer edit and then the row going are heard while it is read', true],
] as const)(
  "keeps a peer read's last listed form of a delivered message: %s",
  async (_, editedAgain) => {
    const newer = { ...listed, prompt: newerText };
    const live = editedAgain ? [[newer], []] : [[]];
    const text = editedAgain ? newerText : listed.prompt;
    await followOutbox();
    await compose({ kind: 'outbox', pending: [pending()] });
    await delivered();
    snapshotQueued = [];
    await act(async () => root.render(<App />));
    await vi.waitFor(() =>
      expect(native.invoke).toHaveBeenCalledWith('tail_from', expect.anything()),
    );
    // The peer synced again: the window reads its snapshot, which lists the
    // message as edited while the window was away, and hears more meanwhile.
    snapshotQueued = [listed];
    let release = () => {};
    snapshotGate = new Promise<void>((resolve) => (release = resolve));
    const reads = () =>
      native.invoke.mock.calls.filter(([command]) => command === 'snapshot').length;
    const before = reads();
    await act(async () => emitNative('river-pilot-peer-synced', { host: peerThread.host }));
    await vi.waitFor(() => expect(reads()).toBe(before + 1));
    for (const queued of live) await peerQueue([...queued]);
    await act(async () => release());
    await vi.waitFor(() => {
      const shown = outboxSnapshot(peerThread.id).find((send) => send.item.id === id);
      expect([shown?.item.text, shown?.delivery, shown?.state]).toEqual([
        text,
        'steer',
        'delivered',
      ]);
    });
  },
);
