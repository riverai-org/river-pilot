// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { act as appAction, backend, workflow } from '../src/api';
import { inboxCounts, inboxSummary } from '../src/destinations';
import { chords, parseChord, runAction } from '../src/keys';
import { createNavigation, NAVIGATION_KEY } from '../src/navigation';
import { defaultConfig, type KeyAction, type NeedsHuman, type Thread } from '../src/types';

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
// Each destination's own view has its own tests; these are about getting to one.
vi.mock('../src/RecordPane', () => ({ RecordPane: () => null }));
vi.mock('../src/Activity', () => ({ Activity: () => null }));
vi.mock('../src/StatusBoard', () => ({ StatusBoard: () => null }));
vi.mock('../src/PullRequestsPage', () => ({ PullRequestsPage: () => null }));
vi.mock('../src/OrphanDrafts', () => ({ OrphanDrafts: () => null }));
vi.mock('../src/NeedsYou', async (original) => ({
  ...(await original<typeof import('../src/NeedsYou')>()),
  NeedsYou: () => null,
}));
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

function thread(id: string): Thread {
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
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
  };
}

function need(id: string, kind: NeedsHuman['kind'], dismissed = false): NeedsHuman {
  return {
    id,
    kind,
    dismissed,
    version: 'v1',
    threadId: 'home',
    threadTitle: 'home',
    title: id,
    url: 'thread:home',
    since: '2026-11-17T12:00:00Z',
  };
}

const needs = [
  need('question', 'question'),
  need('approval', 'approval'),
  need('answered', 'question', true),
  need('decision', 'decision'),
  need('review', 'pr_approval'),
  need('red', 'pr_failed'),
];

async function start(
  needsHuman: NeedsHuman[],
  options?: { threads?: Thread[]; closable?: string[] },
) {
  const threads = options?.threads ?? [thread('home'), thread('other')];
  const closable = options?.closable ?? [];
  // The host never answers an action: nothing here waits on one.
  vi.mocked(appAction).mockImplementation(() => new Promise(() => {}));
  native.invoke.mockImplementation(async (command, args) => {
    if (command === 'rows')
      return {
        entries: threads.map((each) => ({
          tbl: 'threads',
          key: each.id,
          thread: each.id,
          seq: 1,
          row: { id: each.id, body: each },
        })),
        through: 1,
      };
    if (command === 'views') return { outstandingRequests: [], closable };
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
        needsHuman,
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
        'set_menu_keys',
      ].includes(command)
    )
      return;
    if (command === 'attach_host') return '';
    throw new Error(`Unexpected IPC command: ${command}`);
  });
  await act(async () => root.render(<App />));
  await vi.waitFor(() => expect(container.querySelector('[data-thread="other"]')).not.toBeNull());
}

const badge = () =>
  (
    native.invoke.mock.calls.filter(([command]) => command === 'attach_badge').at(-1)?.[1] as
      { count: number | null } | undefined
  )?.count;
const listed = () =>
  [...container.querySelectorAll<HTMLElement>('.destinations [data-destination]')].map(
    (item) => item.dataset.destination,
  );
const page = () =>
  container.querySelector<HTMLElement>('.conversation .destination-page')?.dataset.destination;
const open = (destination: string) =>
  act(async () =>
    container
      .querySelector<HTMLButtonElement>(`.destinations [data-destination="${destination}"]`)!
      .click(),
  );
const location = () =>
  (
    JSON.parse(sessionStorage.getItem(NAVIGATION_KEY)!) as ReturnType<
      ReturnType<typeof createNavigation>['getState']
    >
  ).current.location;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  sessionStorage.clear();
  const storage = new Map([['river-pilot-selected', 'home']]);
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
    method === 'attach' ? { state: 'local' } : { docs: [], skills: [], invalidSkills: [] },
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

it('counts open questions and approvals as waiting, and the rest of the list apart', () => {
  expect(inboxCounts(needs)).toEqual({ waiting: 2, other: 2 });
  expect(inboxCounts([need('answered', 'approval', true), need('red', 'pr_failed')])).toEqual({
    waiting: 0,
    other: 0,
  });
  expect(inboxCounts(undefined)).toEqual({ waiting: 0, other: 0 });
  expect(inboxSummary(needs)).not.toBe(inboxSummary([]));
});

it('counts what waits on the Dock badge, and lists the Overview first with no Inbox', async () => {
  await start(needs);
  await vi.waitFor(() => expect(badge()).toBe(2));
  expect(listed()).toEqual(['overview', 'prs', 'history']);
  await act(async () =>
    native.listeners.get('river-pilot-needs-human')!({
      payload: [...needs, need('second', 'question')],
    }),
  );
  await vi.waitFor(() => expect(badge()).toBe(3));
  // Nothing waiting clears it: no zero on the Dock.
  await act(async () =>
    native.listeners.get('river-pilot-needs-human')!({ payload: [need('decision', 'decision')] }),
  );
  await vi.waitFor(() => expect(badge()).toBeNull());
});

it('opens each destination in the main pane and marks it in the sidebar', async () => {
  await start([]);
  expect(page()).toBeUndefined();
  for (const destination of ['overview', 'prs', 'history']) {
    await open(destination);
    expect(page()).toBe(destination);
    expect(
      [...container.querySelectorAll<HTMLElement>('.destinations [aria-current="page"]')].map(
        (item) => item.dataset.destination,
      ),
    ).toEqual([destination]);
    expect(location()).toMatchObject({ thread: 'home', destination });
  }
});

it("opens Pull requests from the menu bar's Go menu as the sidebar's page", async () => {
  await start([]);
  await act(async () => native.listeners.get('river-pilot-file-action')!({ payload: 'open_prs' }));
  expect(page()).toBe('prs');
});

// Usage analytics count a command where it ran: the native menu's items come past the key
// handler, and a press or an item that changes nothing is no command run.
it('reports a command where it ran, from the menu bar or a key, and not one that changed nothing', async () => {
  await start([]);
  const started = native.invoke.getMockImplementation()!;
  native.invoke.mockImplementation(async (command, args) =>
    command === 'usage_track' || command === 'reconnect_now' ? undefined : started(command, args),
  );
  const commands = () =>
    native.invoke.mock.calls
      .filter(([command]) => command === 'usage_track')
      .map(([, args]) => (args as { event: Record<string, unknown> }).event)
      .filter(({ event }) => event === 'command_run')
      .map(({ command, via }) => `${String(command)} ${String(via)}`);
  const menu = (name: string, payload?: string) =>
    act(async () => native.listeners.get(name)!({ payload }));

  // The File and Go menus' own items.
  await menu('river-pilot-file-action', 'open_prs');
  expect(page()).toBe('prs');
  expect(commands()).toEqual(['open_prs menu']);
  // Showing already: nothing changes, and nothing counts, from the menu or as a sent action.
  await menu('river-pilot-file-action', 'open_prs');
  await act(async () => void runAction('open_prs'));
  expect(commands()).toEqual(['open_prs menu']);

  // View → Refresh, which the host sends on its own event.
  await menu('river-pilot-refresh', 'refresh-thread');
  await menu('river-pilot-refresh', 'refresh-all');
  expect(commands().slice(1)).toEqual(['refresh_thread menu', 'refresh_all menu']);

  // A pressed shortcut counts as a key, once, where the window ran it.
  const press = (action: KeyAction) => {
    const [chord] = chords(defaultConfig, action).map(parseChord);
    const event = new KeyboardEvent('keydown', {
      key: chord.key,
      metaKey: true,
      ctrlKey: true,
      shiftKey: chord.shift,
      altKey: chord.alt,
      bubbles: true,
      cancelable: true,
    });
    return act(async () => void window.dispatchEvent(event));
  };
  await press('toggle_sidebar');
  expect(commands().slice(3)).toEqual(['toggle_sidebar key']);
  // No split to swap or close: the command is turned down, and is not reported.
  await act(async () => void runAction('swap_panes'));
  await act(async () => void runAction('close_pane'));
  expect(commands()).toHaveLength(4);
  // A command the palette or a menu sends is one a menu ran.
  await act(async () => void runAction('toggle_sidebar'));
  expect(commands().slice(4)).toEqual(['toggle_sidebar menu']);
});

it('opens Import sessions from the File menu', async () => {
  vi.mocked(workflow).mockImplementation(async (_id: string, operation: string) =>
    operation === 'import_candidates' ? [] : { prs: [] },
  );
  await start([]);
  expect(container.querySelector('.import-dialog')).toBeNull();
  await act(async () =>
    native.listeners.get('river-pilot-file-action')!({ payload: 'import-sessions' }),
  );
  expect(container.querySelector('.import-dialog')).not.toBeNull();
});

it('returns to the conversation when a thread is selected, the open one included', async () => {
  await start([]);
  const select = (id: string) =>
    act(async () =>
      container.querySelector<HTMLButtonElement>(`[data-thread="${id}"] .thread-select`)!.click(),
    );
  await open('prs');
  await select('home');
  expect(page()).toBeUndefined();
  expect(container.querySelector('.destinations [aria-current="page"]')).toBeNull();
  expect(location()).toMatchObject({ thread: 'home' });
  expect(location().destination).toBeUndefined();
  await open('overview');
  await select('other');
  expect(page()).toBeUndefined();
  expect(location().thread).toBe('other');
});

it("gives a destination the workspace pane's space, and gives the pane back unchanged", async () => {
  localStorage.setItem('river-pilot-left', '240');
  localStorage.setItem('river-pilot-right', '500');
  localStorage.setItem('river-pilot-pane-right', 'shown');
  // The pane beside the chat, as a wide window on a large screen starts.
  localStorage.setItem('river-pilot-pane-start', 'beside');
  await start([]);
  const app = () => container.querySelector<HTMLElement>('.app')!;
  const layout = () => ({ right: app().dataset.right, columns: app().style.gridTemplateColumns });
  const saved = () => [
    localStorage.getItem('river-pilot-left'),
    localStorage.getItem('river-pilot-right'),
    localStorage.getItem('river-pilot-pane-left'),
  ];
  const before = { layout: layout(), saved: saved() };
  expect(before.layout.right).toBe('shown');
  expect(before.layout.columns).toContain('500px');
  await open('prs');
  expect(layout().right).toBe('hidden');
  // The pane's column closes, so the page has the conversation's and the pane's width.
  expect(layout().columns).not.toContain('500px');
  expect(layout().columns).toContain('240px');
  expect(
    layout().columns.trim().endsWith('0 0') || layout().columns.trim().endsWith('0px 0px'),
  ).toBe(true);
  expect(saved()).toEqual(before.saved);
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-thread="home"] .thread-select')!.click(),
  );
  expect({ layout: layout(), saved: saved() }).toEqual(before);
});

it('opens History from the menu bar, where All Work opened the work log', async () => {
  await start([]);
  await act(async () => native.listeners.get('river-pilot-all-work')!({ payload: null }));
  expect(page()).toBe('history');
});

it('pushes system tray state and opens threads selected from the tray menu', async () => {
  const trayState = () =>
    (
      native.invoke.mock.calls.filter(([command]) => command === 'set_tray_state').at(-1)?.[1] as
        { state: { badge: string; needsCount: number; recent: { id: string }[] } } | undefined
    )?.state;
  const blank: Thread = {
    ...thread('blank'),
    title: 'New thread',
    untitled: true,
    lastUsedAt: '2026-12-09T15:00:00Z',
  };
  await start(needs, {
    threads: [
      { ...thread('home'), lastUsedAt: '2026-12-09T12:00:00Z' },
      { ...thread('other'), lastUsedAt: '2026-12-09T13:00:00Z' },
      blank,
    ],
    closable: ['blank'],
  });
  await vi.waitFor(() => {
    expect(trayState()?.badge).toBe('needs_you');
    expect(trayState()?.recent.map((t) => t.id)).toEqual(['other', 'home']);
  });
  expect(trayState()?.needsCount).toBe(4);

  await open('prs');
  expect(page()).toBe('prs');
  await act(async () =>
    native.listeners.get('river-pilot-tray-open')!({
      payload: { threadId: 'other' },
    }),
  );
  await vi.waitFor(() => expect(location().thread).toBe('other'));
  expect(page()).toBeUndefined();

  await act(async () => native.listeners.get('river-pilot-needs-human')!({ payload: [] }));
  await vi.waitFor(() => expect(trayState()?.badge).toBe('none'));
});

it('goes back and forward through destinations like any other place', () => {
  const history = createNavigation({ thread: 'home' }, sessionStorage);
  history.navigate({ thread: 'home', destination: 'inbox' });
  history.navigate({ thread: 'home', destination: 'prs' });
  history.navigate({ thread: 'other' });
  history.go('back');
  expect(history.getState().current.location).toEqual({ thread: 'home', destination: 'prs' });
  history.go('back');
  expect(history.getState().current.location).toEqual({ thread: 'home', destination: 'inbox' });
  history.go('forward');
  expect(history.getState().current.location.destination).toBe('prs');
  // A reload restores the destination it was on.
  history.save();
  expect(createNavigation({}, sessionStorage).getState().current.location.destination).toBe('prs');
});

it('reads a session saved on the work log as History', () => {
  sessionStorage.setItem(
    NAVIGATION_KEY,
    JSON.stringify({
      back: [{ location: { thread: 'home', activity: false } }],
      current: { location: { thread: 'home', activity: true } },
      forward: [],
    }),
  );
  const state = createNavigation({}, sessionStorage).getState();
  expect(state.current.location).toEqual({ thread: 'home', destination: 'history' });
  expect(state.back[0].location).toEqual({ thread: 'home' });
});
