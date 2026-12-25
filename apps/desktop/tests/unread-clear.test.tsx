// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { act as appAction, backend } from '../src/api';
import { defaultConfig, type Action, type Thread } from '../src/types';

const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: native.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, callback: (event: { payload: unknown }) => void) => {
    native.listeners.set(name, callback);
    return () => native.listeners.delete(name);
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
  saveThread: vi.fn(async () => ({})),
  workflow: vi.fn(async () => ({ prs: [] })),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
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

let container: HTMLDivElement;
let root: Root;
let storage: Map<string, string>;

function thread(id: string, unread = false): Thread {
  return {
    id,
    title: id,
    cwd: '/tmp/project',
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
    status: 'idle',
    unread,
    untitled: false,
    queuePaused: false,
    warp: null,
  };
}

/** The host never answers a call: whatever clears must clear without it. */
let hostThreads: Thread[];
let attachState: unknown = { state: 'local' };

async function start(threads: Thread[], host = '') {
  hostThreads = threads;
  vi.mocked(appAction).mockImplementation(() => new Promise(() => {}));
  native.invoke.mockImplementation(async (command, args) => {
    if (command === 'rows') return { entries: hostThreads.map(threadEntry), through: seq };
    if (command === 'views') return { outstandingRequests: [], closable: [] };
    if (command === 'snapshot')
      return {
        warps: [],
        welcome: { threadId: null, dismissed: true },
        config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
        configPath: '/tmp/config.toml',
        home: '/tmp',
        project: null,
        launchThreads: null,
        error: null,
      };
    if (command === 'transcript_page') return { threadId: args?.threadId, items: [], before: null };
    if (
      [
        'frontend_loaded',
        'attach_sync_progress',
        'attach_resumed',
        'attach_badge',
        'set_tray_state',
        'tail_from',
      ].includes(command)
    )
      return;
    if (command === 'attach_host') return host;
    throw new Error(`Unexpected IPC command: ${command}`);
  });
  await act(async () => root.render(<App />));
  await vi.waitFor(() => expect(container.querySelector('[data-thread="news"]')).not.toBeNull());
}

function unread(id: string) {
  return container.querySelector(`[data-thread="${id}"]`)!.hasAttribute('data-unread');
}

let seq = 1;
function threadEntry(thread: Thread) {
  return {
    tbl: 'threads',
    key: thread.id,
    thread: thread.id,
    seq,
    row: { id: thread.id, body: thread },
  };
}

/** The host's row for a thread, as the change log delivers it. */
function emit(event: { thread: Thread }) {
  seq += 1;
  native.listeners.get('river-pilot-rows')!({
    payload: { entries: [threadEntry(event.thread)], through: seq },
  });
  return new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
}

function select(id: string) {
  return act(async () =>
    container.querySelector<HTMLButtonElement>(`[data-thread="${id}"] .thread-select`)!.click(),
  );
}

function calls(action: Action['action']) {
  return vi
    .mocked(appAction)
    .mock.calls.map(([call]) => call)
    .filter((call) => call.action === action);
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  sessionStorage.clear();
  storage = new Map([['river-pilot-selected', 'home']]);
  attachState = { state: 'local' };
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
  vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  vi.mocked(backend).mockImplementation(async (method: string) =>
    method === 'attach' ? attachState : { docs: [], skills: [], invalidSkills: [] },
  );
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  native.listeners.clear();
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const read = (id: string) => ({ action: 'set_unread', id, unread: false });
const selection = (id: string) => ({ action: 'select_thread', id });

async function menu(id: string) {
  await act(async () => {
    container
      .querySelector(`[data-thread="${id}"]`)!
      .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 20, clientY: 20 }));
  });
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.context-menu [role="menuitem"]')!.click(),
  );
}

it('clears a thread on select without waiting for the host', async () => {
  await start([thread('home'), thread('news', true)]);
  expect(unread('news')).toBe(true);
  await select('news');
  expect(unread('news')).toBe(false);
  // The selection marks it read at the host; the window sends nothing else.
  expect(calls('select_thread')).toContainEqual(selection('news'));
  expect(calls('set_unread')).toEqual([]);
});

it('never lets a host state from before the read bring the dot back, and shows news after it', async () => {
  await start([thread('home'), thread('news', true)]);
  await select('news');
  await select('home');
  // States from before the host read the selection still trail on data.
  await act(async () => emit({ thread: thread('news', true) }));
  expect(unread('news')).toBe(false);
  // The host's read lands on data, then news after it.
  await act(async () => emit({ thread: thread('news') }));
  expect(unread('news')).toBe(false);
  await act(async () => emit({ thread: thread('news', true) }));
  expect(unread('news')).toBe(true);
});

it('never shows the thread on screen unread, and shows what its host says once it leaves', async () => {
  await start([thread('home'), thread('news')]);
  await select('news');
  // News lands on the thread on screen; its host (another machine's, say)
  // still has it unread.
  for (let n = 0; n < 5; n++) {
    await act(async () => emit({ thread: thread('news', true) }));
    expect(unread('news')).toBe(false);
  }
  await act(async () => window.dispatchEvent(new Event('blur')));
  expect(unread('news')).toBe(true);
  await act(async () => window.dispatchEvent(new Event('focus')));
  expect(unread('news')).toBe(false);
  expect(calls('set_unread')).toEqual([]);
});

it('keeps a thread the user marked unread while looking at it until they look again', async () => {
  await start([thread('home'), thread('news')]);
  await select('news');
  await menu('news');
  expect(unread('news')).toBe(true);
  expect(calls('set_unread')).toEqual([{ action: 'set_unread', id: 'news', unread: true }]);
  await select('home');
  await select('news');
  expect(unread('news')).toBe(false);
});

it('shows a thread marked unread on screen as unread until it is marked read', async () => {
  await start([thread('home'), thread('news', true)], 'vm');
  await select('news');
  expect(unread('news')).toBe(false);
  // The host still has it unread, so marking it unread changes no thread.
  await menu('news');
  expect(unread('news')).toBe(true);
  await menu('news');
  expect(unread('news')).toBe(false);
  await act(async () => emit({ thread: thread('news') }));
  // A later unread from the host is news on the thread on screen again.
  await act(async () => emit({ thread: thread('news', true) }));
  expect(unread('news')).toBe(false);
});

it('shows news on the selected thread while History replaces it', async () => {
  await start([thread('home'), thread('news')], 'vm');
  await select('news');
  await act(async () => native.listeners.get('river-pilot-all-work')!({ payload: null }));
  await act(async () => emit({ thread: thread('news', true) }));
  expect(unread('news')).toBe(true);
});

it('queues Mark as read from the menu, as before', async () => {
  await start([thread('home'), thread('news', true)]);
  await menu('news');
  expect(unread('news')).toBe(false);
  expect(calls('set_unread')).toEqual([read('news')]);
});

it('shows what the rows say over anything it held once it reads them again', async () => {
  await start([thread('home'), thread('news', true)]);
  await select('news');
  await select('home');
  // The host's read was lost with the link, or another desktop marked the
  // thread unread while it was away.
  hostThreads = [thread('home'), thread('news', true)];
  await act(async () => native.listeners.get('river-pilot-rebase')!({ payload: null }));
  await vi.waitFor(() =>
    expect(native.invoke.mock.calls.filter(([command]) => command === 'rows')).toHaveLength(2),
  );
  await vi.waitFor(() => expect(unread('news')).toBe(true));
});

it("marks an attached window's unread threads, and clears each one as it is shown", async () => {
  await start([thread('home'), thread('news', true), thread('more', true)], 'vm');
  expect([unread('home'), unread('news'), unread('more')]).toEqual([false, true, true]);
  await select('news');
  expect([unread('news'), unread('more')]).toEqual([false, true]);
  // Its host still has it unread; the thread on screen never shows that.
  for (let n = 0; n < 5; n++) await act(async () => emit({ thread: thread('news', true) }));
  expect([unread('news'), unread('more')]).toEqual([false, true]);
  await select('more');
  expect(unread('more')).toBe(false);
});

it('shows news after a menu read the host already confirmed on data', async () => {
  await start([thread('home'), thread('news', true)]);
  await menu('news');
  expect(unread('news')).toBe(false);
  // The read's echo and then news arrive on data before control answers.
  await act(async () => emit({ thread: thread('news') }));
  await act(async () => emit({ thread: thread('news', true) }));
  expect(unread('news')).toBe(true);
});

it('ends the hold on a thread left before the host read it', async () => {
  await start([thread('home'), thread('news', true)]);
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  await select('news');
  // The selection is superseded before the host runs it: no read follows.
  await select('home');
  expect(unread('news')).toBe(false);
  await act(async () => vi.advanceTimersByTime(10_000));
  expect(unread('news')).toBe(true);
  vi.useRealTimers();
});

it('toggles unread on the active thread with the keyboard shortcut', async () => {
  vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  await start([thread('home'), thread('news')]);
  await select('news');
  expect(unread('news')).toBe(false);
  const press = (repeat = false) =>
    act(async () => {
      window.dispatchEvent(
        new KeyboardEvent('keydown', {
          key: 'u',
          code: 'KeyU',
          metaKey: true,
          repeat,
          cancelable: true,
        }),
      );
    });
  await press();
  expect(unread('news')).toBe(true);
  expect(calls('set_unread')).toEqual([{ action: 'set_unread', id: 'news', unread: true }]);
  await press(true);
  expect(unread('news')).toBe(true);
  expect(calls('set_unread')).toEqual([{ action: 'set_unread', id: 'news', unread: true }]);
  await press();
  expect(unread('news')).toBe(false);
});
