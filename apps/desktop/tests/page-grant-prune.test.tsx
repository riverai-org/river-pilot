// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { act as appAction, backend, workflow } from '../src/api';
import { clearPageGrants, decidePage, pageDecision, reloadPageGrants } from '../src/pageBridge';
import {
  clearPageState,
  flushPageState,
  getPageState,
  reloadPageState,
  setPageState,
} from '../src/pageState';
import { defaultConfig, type Thread } from '../src/types';

// Persisted page-reply grants for peer threads deleted while the window was
// closed or disconnected are pruned from `snapshot.deletedThreads` on bootstrap
// and reconnect, while grants for threads on an unavailable/offline host stay.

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

const emitNative = (name: string, payload: unknown) => {
  for (const callback of native.listeners.get(name) ?? []) callback({ payload });
};

let container: HTMLDivElement;
let root: Root;
let snapshotThreads: Thread[];
let snapshotDeletedThreads: string[];

const makeThread = (id: string, host: string): Thread => ({
  id,
  title: id,
  cwd: '/home/dev/project',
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
  status: 'idle',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: null,
  host,
});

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
  localStorage.clear();
  clearPageGrants();
  clearPageState();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  snapshotThreads = [makeThread('peer-live', 'peer-host-1')];
  snapshotDeletedThreads = [];
  vi.mocked(workflow).mockImplementation(async () => ({ prs: [] }));
  vi.mocked(appAction).mockImplementation(() => new Promise(() => {}));
  vi.mocked(backend).mockImplementation(async (method) => {
    if (method === 'hosts') {
      return {
        self: { id: 'self-host', name: 'local' },
        hosts: [
          { id: 'peer-host-1', name: 'vm-1', state: 'connected' },
          { id: 'offline-host', name: 'vm-offline', state: 'reconnecting' },
        ],
        config: { defaultHost: '', hosts: [] },
      };
    }
    return { docs: [], skills: [], invalidSkills: [] };
  });
  native.invoke.mockImplementation(async (command, args) => {
    if (command === 'rows') return { entries: [], through: 0 };
    if (command === 'views') return { outstandingRequests: [], closable: [] };
    if (command === 'snapshot') {
      return {
        threads: snapshotThreads,
        deletedThreads: snapshotDeletedThreads,
        queued: [],
        warps: [],
        welcome: { threadId: null, dismissed: true },
        config: { ...defaultConfig, defaultWorkspace: '/home/dev/project', pageReplies: true },
        configPath: '/home/dev/config.toml',
        home: '/home/dev',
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
  clearPageGrants();
  clearPageState();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it('prunes persisted peer-thread grants from snapshot.deletedThreads on startup and reconnect without pruning unavailable hosts', async () => {
  const deletedWhileClosed = {
    threadId: 'peer-deleted-before-start',
    host: 'peer-host-1',
    path: '/home/dev/cos-dashboard.html',
  };
  const deletedWhileDisconnected = {
    threadId: 'peer-live',
    host: 'peer-host-1',
    path: '/home/dev/cos-dashboard.html',
  };
  const offlineHostThread = {
    threadId: 'peer-on-offline-host',
    host: 'offline-host',
    path: '/home/dev/offline-dashboard.html',
  };

  decidePage(deletedWhileClosed, 'always');
  decidePage(deletedWhileDisconnected, 'always');
  decidePage(offlineHostThread, 'always');
  setPageState(deletedWhileClosed, 'id:dash', { scrollY: 100 });
  setPageState(deletedWhileDisconnected, 'id:dash', { scrollY: 200 });
  setPageState(offlineHostThread, 'id:dash', { scrollY: 300 });
  flushPageState();

  // Startup snapshot omits deleted threads from `threads` (via client_view::snapshot)
  // and lists them in `deletedThreads`. `peer-on-offline-host` is absent simply because
  // its host is offline, NOT deleted.
  snapshotDeletedThreads = [deletedWhileClosed.threadId];

  await act(async () => root.render(<App />));
  await vi.waitFor(() => expect(pageDecision(deletedWhileClosed)).toBeUndefined());
  expect(pageDecision(deletedWhileDisconnected)).toBe('always');
  expect(pageDecision(offlineHostThread)).toBe('always');
  expect(getPageState(deletedWhileClosed, 'id:dash')).toBeUndefined();
  expect(getPageState(deletedWhileDisconnected, 'id:dash')).toEqual({ scrollY: 200 });
  expect(getPageState(offlineHostThread, 'id:dash')).toEqual({ scrollY: 300 });

  // Simulate peer-live being deleted while the window was disconnected, then reconnecting.
  snapshotThreads = [];
  snapshotDeletedThreads = [deletedWhileClosed.threadId, deletedWhileDisconnected.threadId];
  await act(async () => emitNative('river-pilot-peer-synced', { host: 'peer-host-1' }));
  await vi.waitFor(() => expect(pageDecision(deletedWhileDisconnected)).toBeUndefined());

  // Offline host's thread grant & page state MUST NOT be pruned merely because the host is unavailable.
  expect(pageDecision(offlineHostThread)).toBe('always');
  expect(getPageState(deletedWhileDisconnected, 'id:dash')).toBeUndefined();
  expect(getPageState(offlineHostThread, 'id:dash')).toEqual({ scrollY: 300 });

  // Verify the prunes persisted in localStorage across reload.
  reloadPageGrants();
  reloadPageState();
  expect(pageDecision(deletedWhileClosed)).toBeUndefined();
  expect(pageDecision(deletedWhileDisconnected)).toBeUndefined();
  expect(pageDecision(offlineHostThread)).toBe('always');
  expect(getPageState(deletedWhileClosed, 'id:dash')).toBeUndefined();
  expect(getPageState(deletedWhileDisconnected, 'id:dash')).toBeUndefined();
  expect(getPageState(offlineHostThread, 'id:dash')).toEqual({ scrollY: 300 });
});
