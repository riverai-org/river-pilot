// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { act as appAction, backend, workflow } from '../src/api';
import { loadDeferred } from '../src/state';
import { EMPTY_SLOTS, savedEmptySlots } from '../src/sidebarFocus';
import { LinkError } from '../src/linkError';
import { defaultConfig, type Config, type Thread } from '../src/types';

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
vi.mock('../src/Toast', () => ({ Toast: () => null, showToast: vi.fn() }));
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

const peerSnapshot: Thread[] = [];
let rowsGate: Promise<void> | undefined;
let snapshotGate: Promise<void> | undefined;
let container: HTMLDivElement;
let root: Root;
let seq = 0;

function thread(id: string, warp: string | null, position: number): Thread {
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
    position,
    draft: '',
    document: '',
    scroll: 0,
    status: 'idle',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp,
  };
}

function entry(tbl: 'threads' | 'warps', body: { id: string }) {
  seq += 1;
  return {
    tbl,
    key: body.id,
    thread: tbl === 'threads' ? body.id : null,
    seq,
    row: { id: body.id, body },
  };
}

/** One commit of the host's store, as its change log delivers it. */
function commit(threads: Thread[]) {
  const entries = threads.map((row) => entry('threads', row));
  native.listeners.get('river-pilot-rows')!({ payload: { entries, through: seq } });
}

function deleted(id: string) {
  seq += 1;
  const entries = [{ tbl: 'threads', key: id, thread: id, seq, row: null }];
  native.listeners.get('river-pilot-rows')!({ payload: { entries, through: seq } });
}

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
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  native.listeners.clear();
  localStorage.clear();
  peerSnapshot.length = 0;
  rowsGate = undefined;
  snapshotGate = undefined;
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

const alpha = { id: 'alpha', name: 'Alpha', color: 1 };
const beta = { id: 'beta', name: 'Beta', color: 2 };
const gamma = { id: 'gamma', name: 'Gamma', color: 3 };

/** The App on `threads` and `warps`, with every create the host holds until `reply`. */
async function start(
  threads: Thread[],
  warps: { id: string; name: string; color: number }[],
  settings: Partial<Config> = {},
) {
  const replies = new Map<
    string,
    { resolve: (created: Thread) => void; reject: (error: Error) => void }
  >();
  vi.mocked(workflow).mockImplementation(async (id, operation) =>
    operation === 'create'
      ? new Promise((resolve, reject) => replies.set(id, { resolve, reject }))
      : { prs: [] },
  );
  vi.mocked(appAction).mockImplementation(() => new Promise(() => {}));
  vi.mocked(backend).mockImplementation(async () => ({ docs: [], skills: [], invalidSkills: [] }));
  native.invoke.mockImplementation(async (command, args) => {
    if (command === 'rows') {
      await rowsGate;
      seq = 0;
      const entries = [
        ...threads.map((row) => entry('threads', row)),
        ...warps.map((row) => entry('warps', row)),
      ];
      return { entries, through: seq };
    }
    if (command === 'views') return { outstandingRequests: [], closable: [] };
    if (command === 'snapshot') {
      const gate = snapshotGate;
      const peerThreads = [...peerSnapshot];
      await gate;
      return {
        threads: peerThreads,
        warps,
        welcome: { threadId: null, dismissed: true },
        config: { ...defaultConfig, defaultWorkspace: '/tmp/project', ...settings },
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
  await act(async () => root.render(<App />));
  await vi.waitFor(() =>
    expect([...warpOrder()].sort()).toEqual(warps.map((warp) => warp.id).sort()),
  );
  const sections = new Map(warps.map((warp) => [warp.id, section(warp.id)]));
  const order = warpOrder();
  const click = async (label: string) => {
    const before = new Set(creates());
    await act(async () =>
      container.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`)!.click(),
    );
    const id = creates().find((id) => !before.has(id));
    expect(id).toBeDefined();
    return id!;
  };
  /** Every warp section is the node it was at the start. */
  const mounted = () => {
    for (const [id, element] of sections) expect(section(id)).toBe(element);
  };
  return {
    create: (name: string) => click(`New thread in ${name}`),
    quick: () => click('New thread'),
    async reply(created: Thread) {
      await act(async () => replies.get(created.id)!.resolve(created));
    },
    drop: (id: string) => replies.get(id)!.reject(new LinkError('the link to vm closed')),
    mounted,
    /** No warp moved or remounted. */
    unchanged() {
      expect(warpOrder()).toEqual(order);
      mounted();
    },
  };
}

function creates() {
  return vi
    .mocked(workflow)
    .mock.calls.filter(([, operation]) => operation === 'create')
    .map(([id]) => id);
}

function sidebar() {
  return [
    ...container.querySelectorAll<HTMLElement>(
      '.thread-list[data-placement="active"] :is(section.warp, .thread-row[data-thread])',
    ),
  ].map((element) => element.dataset.warp ?? element.dataset.thread);
}

function warpOrder() {
  return [
    ...container.querySelectorAll<HTMLElement>(
      '.thread-list[data-placement="active"] section.warp',
    ),
  ].map((element) => element.dataset.warp);
}

function section(id: string) {
  return container.querySelector(`section.warp[data-warp="${id}"]`);
}

function row(id: string) {
  return container.querySelector(`.thread-row[data-thread="${id}"]`);
}

function created(id: string, warp: string | null, position: number): Thread {
  return { ...thread(id, warp, position), title: 'New thread', untitled: true };
}

it('the title bar names the open thread’s warp, so threads that share a title can be told apart', async () => {
  await start(
    [
      { ...thread('jev-captain', 'jev', 0), title: 'Captain' },
      { ...thread('voice-captain', 'voice', 1), title: 'Captain' },
      { ...thread('solo', null, 2), title: 'Solo' },
    ],
    [
      { id: 'jev', name: 'JEV', color: 1 },
      { id: 'voice', name: 'Voice', color: 2 },
    ],
  );
  const open = async (id: string) => {
    await act(async () =>
      container.querySelector<HTMLButtonElement>(`[data-thread="${id}"] .thread-select`)!.click(),
    );
    const bar = container.querySelector('.title-bar')!;
    return {
      warp: bar.querySelector('.title-warp')?.textContent,
      heading: bar.querySelector('h1')!.textContent,
    };
  };
  expect(await open('jev-captain')).toEqual({ warp: 'JEV', heading: 'Captain' });
  expect(await open('voice-captain')).toEqual({ warp: 'Voice', heading: 'Captain' });
  // The warp's name comes ahead of the title, where a long title cannot push it out of view.
  const bar = container.querySelector('.title-bar')!;
  expect(
    bar.querySelector('.title-warp')!.compareDocumentPosition(bar.querySelector('h1')!) &
      Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  expect(await open('solo')).toEqual({ warp: undefined, heading: 'Solo' });
  expect(bar.querySelector('.title-warp-separator')).toBeNull();
});

it.each([
  { setting: 'turned off', titleBar: { warpName: false }, shown: undefined },
  { setting: 'a host from before the setting', titleBar: undefined, shown: 'JEV' },
])('the title bar’s warp name follows its setting: $setting', async ({ titleBar, shown }) => {
  await start(
    [{ ...thread('jev-captain', 'jev', 0), title: 'Captain' }],
    [{ id: 'jev', name: 'JEV', color: 1 }],
    { titleBar },
  );
  await act(async () =>
    container
      .querySelector<HTMLButtonElement>('[data-thread="jev-captain"] .thread-select')!
      .click(),
  );
  const bar = container.querySelector('.title-bar')!;
  await vi.waitFor(() => expect(bar.querySelector('h1')!.textContent).toBe('Captain'));
  expect(bar.querySelector('.title-warp')?.textContent).toBe(shown);
  expect(bar.querySelector('.title-warp-separator') !== null).toBe(shown !== undefined);
});

it('moves a clamped empty warp above the remaining row after retirements', async () => {
  vi.stubGlobal('CSS', { escape: (id: string) => id });
  localStorage.setItem(EMPTY_SLOTS, JSON.stringify({ gamma: 3 }));
  await start([thread('c', null, 0)], [gamma]);
  expect(sidebar()).toEqual(['c', 'gamma']);
  const boxes = mockDragBoxes();
  try {
    await act(async () => {
      container
        .querySelector('[data-warp="gamma"] .warp-header')!
        .dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, clientY: 155 }));
      window.dispatchEvent(new PointerEvent('pointermove', { clientY: 45 }));
      window.dispatchEvent(new PointerEvent('pointerup', { clientY: 45 }));
    });
    expect(savedEmptySlots()).toEqual({ gamma: 0 });
    expect(sidebar()).toEqual(['gamma', 'c']);
  } finally {
    boxes.mockRestore();
  }
});

function mockDragBoxes(alphaTop = 60, gammaTop = 140) {
  return vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
    this: HTMLElement,
  ) {
    if (this.tagName === 'NAV') return new DOMRect(0, 0, 200, 500);
    const top = this.closest('[data-warp="beta"]')
      ? 200
      : this.closest('[data-warp="gamma"]')
        ? gammaTop
        : this.closest('[data-warp="alpha"]')
          ? alphaTop
          : 60;
    return new DOMRect(
      0,
      top +
        (this.matches('.thread-family') ? 30 : 0) +
        (this.matches('.thread-family ~ .thread-family') ? 35 : 0),
      200,
      this.matches('.warp') ? 70 : 30,
    );
  });
}

it.each([
  { moveEmpty: false, restart: false, accepted: true },
  { moveEmpty: true, restart: false, accepted: true },
  { moveEmpty: true, restart: true, accepted: true },
  { moveEmpty: true, restart: true, accepted: false },
])(
  'restores empty warp order after a loose drop (move empty: $moveEmpty, restart: $restart, accepted: $accepted)',
  async ({ moveEmpty, restart, accepted }) => {
    vi.stubGlobal('CSS', { escape: (id: string) => id });
    localStorage.setItem(EMPTY_SLOTS, JSON.stringify({ gamma: 1 }));
    const warps = [alpha, beta, gamma];
    const initial = [thread('a', 'alpha', 0), thread('b', 'alpha', 1), thread('c', 'beta', 2)];
    await start(initial, warps);
    const boxes = mockDragBoxes();
    let answer!: () => void;
    const pending = () =>
      new Promise<Record<string, never>>((resolve, reject) => {
        answer = () => (accepted ? resolve({}) : reject(new Error('Move refused')));
      });
    vi.mocked(appAction).mockImplementation(pending);
    try {
      await act(async () => {
        row('a')!.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, clientY: 100 }));
        window.dispatchEvent(new PointerEvent('pointermove', { clientY: 310 }));
        window.dispatchEvent(new PointerEvent('pointerup', { clientY: 310 }));
      });
      expect(
        vi.mocked(appAction).mock.calls.find(([a]) => a.action === 'move_thread')?.[0],
      ).toMatchObject({
        id: 'a',
        warp: null,
        position: 2,
      });
      if (moveEmpty) {
        await act(async () => {
          section('gamma')!
            .querySelector('.warp-header')!
            .dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, clientY: 155 }));
          window.dispatchEvent(new PointerEvent('pointermove', { clientY: 340 }));
          window.dispatchEvent(new PointerEvent('pointerup', { clientY: 340 }));
        });
        expect(sidebar().at(-1)).toBe('gamma');
      }
      if (restart) {
        act(() => root.unmount());
        native.listeners.clear();
        root = createRoot(container);
        await start(initial, warps);
        vi.mocked(appAction).mockImplementation(pending);
        await act(async () =>
          native.listeners.get('river-pilot-peer-synced')!({ payload: { host: 'hub' } }),
        );
      }
      await act(async () => answer());
      expect(savedEmptySlots()).toEqual({ gamma: !accepted ? 2 : moveEmpty ? 3 : 1 });
      act(() => root.unmount());
      native.listeners.clear();
      root = createRoot(container);
      if (!accepted) {
        await start(initial, warps);
        expect(sidebar()).toEqual(['alpha', 'a', 'b', 'beta', 'c', 'gamma']);
        return;
      }
      await start([thread('b', 'alpha', 0), thread('c', 'beta', 1), thread('a', null, 2)], warps);
      expect(sidebar()).toEqual(
        moveEmpty
          ? ['alpha', 'b', 'beta', 'c', 'a', 'gamma']
          : ['alpha', 'b', 'gamma', 'beta', 'c', 'a'],
      );
    } finally {
      boxes.mockRestore();
    }
  },
);

it('does not reorder threads while the active list hides empty warps', async () => {
  vi.stubGlobal('CSS', { escape: (id: string) => id });
  await start([thread('a', null, 0), thread('b', 'beta', 1)], [beta]);
  row('a')!.closest('.thread-list')!.setAttribute('data-filtered', 'true');
  const boxes = mockDragBoxes();
  try {
    await act(async () => {
      row('a')!.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointermove', { clientY: 215 }));
      window.dispatchEvent(new PointerEvent('pointerup', { clientY: 215 }));
    });
    expect(sidebar()).toEqual(['a', 'beta', 'b']);
    expect(
      vi.mocked(appAction).mock.calls.some(([action]) => action.action === 'move_thread'),
    ).toBe(false);
  } finally {
    boxes.mockRestore();
  }
});

it.each([true, false])(
  'splices a downward move before the next empty warp drag (accepted: %s)',
  async (accepted) => {
    vi.stubGlobal('CSS', { escape: (id: string) => id });
    const initial = [thread('a', null, 0), thread('b', null, 1)];
    await start(initial, [gamma]);
    let answer!: () => void;
    vi.mocked(appAction).mockImplementation(
      () =>
        new Promise((resolve, reject) => {
          answer = () => (accepted ? resolve({}) : reject(new Error('Move refused')));
        }),
    );
    const boxes = mockDragBoxes(60, 220);
    try {
      await act(async () => {
        row('a')!.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, clientY: 100 }));
        window.dispatchEvent(new PointerEvent('pointermove', { clientY: 175 }));
        window.dispatchEvent(new PointerEvent('pointerup', { clientY: 175 }));
      });
      expect(sidebar()).toEqual(['b', 'a', 'gamma']);
      await act(async () => {
        section('gamma')!
          .querySelector('.warp-header')!
          .dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, clientY: 150 }));
        window.dispatchEvent(new PointerEvent('pointermove', { clientY: 110 }));
        window.dispatchEvent(new PointerEvent('pointerup', { clientY: 110 }));
      });
      expect(sidebar()).toEqual(['b', 'gamma', 'a']);
      await act(async () => answer());
      const expected = accepted ? ['b', 'gamma', 'a'] : ['gamma', 'a', 'b'];
      expect(sidebar()).toEqual(expected);
      act(() => root.unmount());
      native.listeners.clear();
      root = createRoot(container);
      await start(accepted ? [thread('b', null, 0), thread('a', null, 1)] : initial, [gamma]);
      expect(sidebar()).toEqual(expected);
    } finally {
      boxes.mockRestore();
    }
  },
);

it('keeps a moving family together when an empty warp is dragged before acknowledgement', async () => {
  vi.stubGlobal('CSS', { escape: (id: string) => id });
  localStorage.setItem(EMPTY_SLOTS, JSON.stringify({ gamma: 1 }));
  const family = [
    thread('a', null, 0),
    { ...thread('d', null, 1), parent: 'a' },
    { ...thread('e', null, 2), parent: 'd' },
  ];
  const others = [thread('b', 'beta', 3), thread('c', 'alpha', 4)];
  const warps = [beta, gamma, alpha];
  await start([...family, ...others], warps);
  let answer!: () => void;
  vi.mocked(appAction).mockImplementation(
    () =>
      new Promise((resolve) => {
        answer = () => resolve({});
      }),
  );
  const boxes = mockDragBoxes(300);
  try {
    await act(async () => {
      row('a')!.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, clientY: 100 }));
      window.dispatchEvent(new PointerEvent('pointermove', { clientY: 215 }));
      window.dispatchEvent(new PointerEvent('pointerup', { clientY: 215 }));
    });
    expect(warpOrder()).toEqual(['gamma', 'beta', 'alpha']);
    await act(async () => {
      section('gamma')!
        .querySelector('.warp-header')!
        .dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, clientY: 150 }));
      window.dispatchEvent(new PointerEvent('pointermove', { clientY: 285 }));
      window.dispatchEvent(new PointerEvent('pointerup', { clientY: 285 }));
    });
    await act(async () => answer());
    act(() => root.unmount());
    native.listeners.clear();
    root = createRoot(container);
    await start([...family.map((t) => ({ ...t, warp: 'beta' })), ...others], warps);
    expect(warpOrder()).toEqual(['beta', 'gamma', 'alpha']);
  } finally {
    boxes.mockRestore();
  }
});

it.each([true, false])(
  'keeps a newly arrived warp above an empty warp across a pending move (accepted: %s)',
  async (accepted) => {
    vi.stubGlobal('CSS', { escape: (id: string) => id });
    localStorage.setItem(EMPTY_SLOTS, JSON.stringify({ gamma: 1 }));
    const initial = [thread('a', null, 0), thread('b', 'beta', 1)];
    await start(initial, [beta, gamma]);
    let answer!: () => void;
    vi.mocked(appAction).mockImplementation(
      () =>
        new Promise((resolve, reject) => {
          answer = () => (accepted ? resolve({}) : reject(new Error('Move refused')));
        }),
    );
    const boxes = mockDragBoxes();
    try {
      await act(async () => {
        row('a')!.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, clientY: 100 }));
        window.dispatchEvent(new PointerEvent('pointermove', { clientY: 215 }));
        window.dispatchEvent(new PointerEvent('pointerup', { clientY: 215 }));
      });
      await act(async () => {
        const entries = [entry('warps', alpha)];
        native.listeners.get('river-pilot-rows')!({ payload: { entries, through: seq } });
      });
      expect(warpOrder()).toEqual(['gamma', 'beta', 'alpha']);
      await act(async () => {
        section('alpha')!
          .querySelector('.warp-header')!
          .dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, clientY: 75 }));
        window.dispatchEvent(new PointerEvent('pointermove', { clientY: 45 }));
        window.dispatchEvent(new PointerEvent('pointerup', { clientY: 45 }));
      });
      expect(warpOrder()).toEqual(['alpha', 'gamma', 'beta']);
      await act(async () => answer());
      act(() => root.unmount());
      native.listeners.clear();
      root = createRoot(container);
      await start(accepted ? [thread('a', 'beta', 0), initial[1]] : initial, [beta, gamma, alpha]);
      expect(warpOrder()).toEqual(['alpha', 'gamma', 'beta']);
    } finally {
      boxes.mockRestore();
    }
  },
);

it.each(
  ['a', 'b'].flatMap((first) => ['shared', 'separate', 'unsaved'].map((mode) => ({ first, mode }))),
)('rebases $mode moves when $first replies first', async ({ first, mode }) => {
  const shared = mode === 'shared';
  const unsaved = mode === 'unsaved';
  vi.stubGlobal('CSS', { escape: (id: string) => id });
  if (!unsaved) localStorage.setItem(EMPTY_SLOTS, JSON.stringify({ gamma: shared ? 1 : 2 }));
  await start(
    [
      thread('a', unsaved ? null : 'alpha', 0),
      thread('b', shared ? 'alpha' : null, 1),
      thread('c', 'beta', 2),
    ],
    unsaved ? [beta, gamma] : [alpha, beta, gamma],
  );
  const answers = new Map<string, () => void>();
  vi.mocked(appAction).mockImplementation(
    (action) =>
      new Promise((resolve, reject) => {
        if (action.action === 'move_thread')
          answers.set(action.id, () =>
            !unsaved && action.id === 'a' ? reject(new Error('Move refused')) : resolve({}),
          );
      }),
  );
  const boxes = mockDragBoxes();
  try {
    for (const id of ['a', 'b']) {
      if (id === 'b') expect(sidebar()[0]).toBe(shared ? 'alpha' : 'b');
      await act(async () => {
        row(id)!.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, clientY: 100 }));
        window.dispatchEvent(new PointerEvent('pointermove', { clientY: 215 }));
        window.dispatchEvent(new PointerEvent('pointerup', { clientY: 215 }));
      });
    }
    expect(savedEmptySlots()).toEqual(unsaved ? {} : { gamma: shared ? 1 : 2 });
    expect(warpOrder()[0]).toBe(unsaved ? 'beta' : 'gamma');
    for (const id of [first, first === 'a' ? 'b' : 'a']) await act(async () => answers.get(id)!());
    expect(savedEmptySlots().gamma).toBe(1);
    expect(warpOrder()).toEqual(unsaved ? ['beta', 'gamma'] : ['alpha', 'gamma', 'beta']);
    if (shared) {
      act(() => root.unmount());
      native.listeners.clear();
      root = createRoot(container);
      await start(
        [thread('a', 'alpha', 0), thread('c', 'beta', 1), thread('b', 'beta', 2)],
        [alpha, beta, gamma],
      );
      expect(warpOrder()).toEqual(['alpha', 'gamma', 'beta']);
    }
  } finally {
    boxes.mockRestore();
  }
});

it.each([
  [true, true],
  [true, false],
  [false, true],
  [false, false],
])(
  'saves empty positions only after host acceptance (accepted: %s, restart: %s)',
  async (accepted, restart) => {
    vi.stubGlobal('CSS', { escape: (id: string) => id });
    localStorage.setItem(EMPTY_SLOTS, JSON.stringify({ gamma: 1 }));
    await start(
      [thread('a', restart ? 'alpha' : null, 0), thread('b', 'beta', 1)],
      restart ? [alpha, beta, gamma] : [beta, gamma],
    );
    let answer!: () => void;
    vi.mocked(appAction).mockImplementation(
      () =>
        new Promise((resolve, reject) => {
          answer = () => (accepted ? resolve({}) : reject(new Error('Move refused')));
        }),
    );
    const boxes = mockDragBoxes();
    try {
      await act(async () => {
        row('a')!.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, clientY: 100 }));
        window.dispatchEvent(new PointerEvent('pointermove', { clientY: 215 }));
        window.dispatchEvent(new PointerEvent('pointerup', { clientY: 215 }));
      });
      expect(
        vi
          .mocked(appAction)
          .mock.calls.some(([action]) => action.action === 'move_thread' && action.warp === 'beta'),
      ).toBe(true);
      expect(savedEmptySlots()).toEqual({ gamma: 1 });
      expect(warpOrder().indexOf('gamma')).toBeLessThan(warpOrder().indexOf('beta'));
      if (!restart) {
        // Reorder the same thread within its destination before the first reply.
        await act(async () => {
          row('a')!.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, clientY: 245 }));
          window.dispatchEvent(new PointerEvent('pointermove', { clientY: 215 }));
          window.dispatchEvent(new PointerEvent('pointerup', { clientY: 215 }));
        });
        expect(
          loadDeferred(localStorage, 'hub').filter((edit) => edit.action.action === 'move_thread'),
        ).toHaveLength(2);
        expect(savedEmptySlots()).toEqual({ gamma: 1 });
        await act(async () => {
          answer();
        });
      }
      if (restart) {
        act(() => root.unmount());
        native.listeners.clear();
        const pending = vi.mocked(appAction).getMockImplementation()!;
        vi.mocked(appAction).mockClear();
        root = createRoot(container);
        await start([thread('a', 'alpha', 0), thread('b', 'beta', 1)], [alpha, beta, gamma]);
        vi.mocked(appAction).mockImplementation(pending);
        await act(async () =>
          native.listeners.get('river-pilot-peer-synced')!({ payload: { host: 'hub' } }),
        );
        expect(
          vi.mocked(appAction).mock.calls.some(([action]) => action.action === 'move_thread'),
        ).toBe(true);
        expect(savedEmptySlots()).toEqual({ gamma: 1 });
      }
      await act(async () => {
        answer();
      });
      expect(
        loadDeferred(localStorage, 'hub').some((intent) => intent.action.action === 'move_thread'),
      ).toBe(false);
      expect(savedEmptySlots()).toEqual({ gamma: accepted ? 0 : 1 });
      if (!accepted)
        expect(sidebar()).toEqual([...(restart ? ['alpha'] : []), 'a', 'gamma', 'beta', 'b']);
    } finally {
      boxes.mockRestore();
    }
  },
);

it('keeps the first active slot free of empty warps', async () => {
  await start(
    [thread('loose', null, 0), thread('member', 'busy', 1)],
    [
      { id: 'busy', name: 'Busy', color: 1 },
      { id: 'empty', name: 'Empty', color: 2 },
    ],
  );
  expect(sidebar()).toEqual(['loose', 'busy', 'member', 'empty']);
});

it('a thread created in a warp that is not first takes its slot in that warp and moves no warp', async () => {
  const app = await start(
    [thread('a1', 'alpha', 0), thread('b1', 'beta', 1), thread('loose', null, 2)],
    [alpha, beta],
  );
  const id = await app.create('Beta');
  const inPlace = ['alpha', 'a1', 'beta', 'b1', id, 'loose'];
  expect(sidebar()).toEqual(inPlace);
  app.unchanged();
  const provisional = row(id);
  expect(provisional?.closest('section.warp')).toBe(section('beta'));

  const host = created(id, 'beta', 2);
  for (const step of [
    () => commit([host, thread('loose', null, 3)]),
    () => app.reply(host),
    () => commit([{ ...host, model: 'gpt-5.5' }]),
  ]) {
    await act(async () => step());
    expect(sidebar()).toEqual(inPlace);
    app.unchanged();
    expect(row(id)).toBe(provisional);
  }
});

it('a pending thread keeps its slot while another create shifts the threads around it', async () => {
  const app = await start(
    [thread('a1', 'alpha', 0), thread('b1', 'beta', 1), thread('loose', null, 2)],
    [alpha, beta],
  );
  const inBeta = await app.create('Beta');
  const inAlpha = await app.create('Alpha');
  const inPlace = ['alpha', 'a1', inAlpha, 'beta', 'b1', inBeta, 'loose'];
  expect(sidebar()).toEqual(inPlace);
  const alphaHost = created(inAlpha, 'alpha', 1);
  const betaHost = created(inBeta, 'beta', 3);
  for (const step of [
    () => commit([alphaHost, thread('b1', 'beta', 2), thread('loose', null, 3)]),
    () => app.reply(alphaHost),
    () => commit([betaHost, thread('loose', null, 4)]),
    () => app.reply(betaHost),
  ]) {
    await act(async () => step());
    expect(sidebar()).toEqual(inPlace);
    app.unchanged();
  }
});

it("an empty warp's first thread keeps its section mounted at the end", async () => {
  const app = await start([thread('a1', 'alpha', 0), thread('loose', null, 1)], [alpha, gamma]);
  expect(sidebar()).toEqual(['alpha', 'a1', 'loose', 'gamma']);
  const id = await app.create('Gamma');
  const moved = ['alpha', 'a1', 'loose', 'gamma', id];
  expect(sidebar()).toEqual(moved);
  app.mounted();
  const provisional = row(id);
  const host = created(id, 'gamma', 2);
  for (const step of [() => commit([host]), () => app.reply(host)]) {
    await act(async () => step());
    expect(sidebar()).toEqual(moved);
    app.mounted();
    expect(row(id)).toBe(provisional);
  }
});

it('quick threads pending together keep their creation order through unrelated updates', async () => {
  const app = await start([thread('a1', 'alpha', 0), thread('loose', null, 1)], [alpha]);
  const first = await app.quick();
  const second = await app.quick();
  const order = ['alpha', 'a1', 'loose', first, second];
  expect(sidebar()).toEqual(order);
  const rows = [row(first), row(second)];
  for (const step of [
    () => commit([{ ...thread('loose', null, 1), title: 'renamed' }]),
    () => commit([{ ...thread('a1', 'alpha', 0), status: 'running' }]),
    () => commit([created(first, null, 2)]),
    () => commit([created(second, null, 3)]),
  ]) {
    await act(async () => step());
    expect(sidebar()).toEqual(order);
    app.unchanged();
    expect(row(first)).toBe(rows[0]);
    expect(row(second)).toBe(rows[1]);
  }
});

it('a host that adds the thread to its warp after creating it moves no warp and ends in place', async () => {
  const app = await start(
    [thread('a1', 'alpha', 0), thread('b1', 'beta', 1), thread('loose', null, 2)],
    [alpha, beta],
  );
  const id = await app.create('Beta');
  const outside = created(id, null, 3);
  const joined = { ...outside, warp: 'beta', position: 2 };
  for (const step of [
    () => commit([outside]),
    () => commit([joined, thread('loose', null, 3)]),
    () => app.reply(joined),
  ]) {
    await act(async () => step());
    app.unchanged();
  }
  expect(sidebar()).toEqual(['alpha', 'a1', 'beta', 'b1', id, 'loose']);
});

it("a created thread stays in its slot from the reply until the host's row, through unrelated rows", async () => {
  const hosted = [thread('loose', null, 0)];
  const app = await start(hosted, []);
  const id = await app.quick();
  const order = ['loose', id];
  const shown = row(id);
  const host = created(id, null, 1);
  hosted.push(host);
  for (const step of [
    () => app.reply(host),
    () => commit([{ ...thread('loose', null, 0), title: 'renamed' }]),
    () => commit([host]),
    () => commit([{ ...thread('loose', null, 0), status: 'running' }]),
  ]) {
    await act(async () => step());
    expect(sidebar()).toEqual(order);
    expect(row(id)).toBe(shown);
  }
});

it('a created thread the host deletes before its first row stays gone', async () => {
  const app = await start([thread('loose', null, 0)], []);
  const id = await app.quick();
  await act(async () => app.reply(created(id, null, 1)));
  await act(async () => deleted(id));
  await act(async () => commit([{ ...thread('loose', null, 0), title: 'renamed' }]));
  expect(sidebar()).toEqual(['loose']);
});

it('a bootstrap keeps an unanswered create and drops an answered one it does not hold', async () => {
  const app = await start([thread('loose', null, 0)], []);
  const id = await app.quick();
  const rebase = () => native.listeners.get('river-pilot-rebase')!({ payload: null });
  await act(async () => rebase());
  await vi.waitFor(() => expect(sidebar()).toEqual(['loose', id]));
  await app.reply(created(id, null, 1));
  await act(async () => rebase());
  await vi.waitFor(() => expect(sidebar()).toEqual(['loose']));
});

it('a create whose host row came first stays, and is selected, when its answer is lost', async () => {
  const app = await start([thread('loose', null, 0)], []);
  const id = await app.quick();
  const shown = row(id);
  await act(async () => commit([created(id, null, 1)]));
  await act(async () => app.drop(id));
  expect(sidebar()).toEqual(['loose', id]);
  expect(row(id)).toBe(shown);
  expect(row(id)?.classList.contains('selected')).toBe(true);
  expect(creates()).toEqual([id]);
});

it('a lost answer keeps the row unconfirmed through a bootstrap that lacks it, until its host row selects it', async () => {
  const app = await start([thread('loose', null, 0)], []);
  const id = await app.quick();
  const shown = row(id);
  await act(async () => app.drop(id));
  await vi.waitFor(() => expect(row(id)?.hasAttribute('data-unconfirmed')).toBe(true));
  const reads = () => native.invoke.mock.calls.filter(([command]) => command === 'rows').length;
  await act(async () => native.listeners.get('river-pilot-rebase')!({ payload: null }));
  await vi.waitFor(() => expect(reads()).toBe(2));
  await act(async () => {});
  expect(sidebar()).toEqual(['loose', id]);
  expect(row(id)).toBe(shown);

  await act(async () => commit([created(id, null, 1)]));
  await vi.waitFor(() => expect(row(id)?.hasAttribute('data-unconfirmed')).toBe(false));
  expect(row(id)).toBe(shown);
  expect(row(id)?.classList.contains('selected')).toBe(true);
  expect(creates()).toEqual([id]);
});

it('a deletion replayed by a bootstrap releases an unanswered create', async () => {
  const app = await start([thread('loose', null, 0)], []);
  const id = await app.quick();
  await act(async () => {
    native.listeners.get('river-pilot-rebase')!({ payload: null });
    native.listeners.get('river-pilot-event')!({
      payload: { kind: 'threadDeleted', threadId: id },
    });
  });
  await vi.waitFor(() => expect(sidebar()).toEqual(['loose']));
  await app.reply(created(id, null, 1));
  expect(sidebar()).toEqual(['loose']);
});

it('a bootstrap drops a create answered during it whose deletion its read covers', async () => {
  const app = await start([thread('loose', null, 0)], []);
  const id = await app.quick();
  let release = () => {};
  rowsGate = new Promise<void>((resolve) => (release = () => resolve()));
  await act(async () => native.listeners.get('river-pilot-rebase')!({ payload: null }));
  await app.reply(created(id, null, 1));
  const gone = { tbl: 'threads', key: id, thread: id, seq: 1, row: null };
  await act(async () =>
    native.listeners.get('river-pilot-rows')!({ payload: { entries: [gone], through: 1 } }),
  );
  await act(async () => release());
  await vi.waitFor(() => expect(sidebar()).toEqual(['loose']));
});

it("a peer create answered after a reconnect's read reads again, and goes when that read lacks it", async () => {
  const hosted = [thread('loose', null, 0)];
  const app = await start(hosted, []);
  const local = await app.quick();
  const remote = await app.quick();
  await act(async () => native.listeners.get('river-pilot-resync')!({ payload: null }));
  hosted.push(created(local, null, 1));
  await app.reply(created(local, null, 1));
  await app.reply({ ...created(remote, null, 2), host: 'peer-host' });
  await vi.waitFor(() => expect(sidebar()).toEqual(['loose', local]));
});

it('a host row and a lost answer that both land before a render confirm and select the create', async () => {
  const app = await start([thread('loose', null, 0)], []);
  const id = await app.quick();
  await act(async () => {
    commit([{ ...thread('loose', null, 0), title: 'renamed' }]);
    commit([created(id, null, 1)]);
    app.drop(id);
  });
  expect(sidebar()).toEqual(['loose', id]);
  expect(row(id)?.hasAttribute('data-unconfirmed')).toBe(false);
  expect(row(id)?.classList.contains('selected')).toBe(true);
});

it('a peer read that starts during a bootstrap and lands after it keeps a deletion made during it', async () => {
  const app = await start([thread('loose', null, 0)], []);
  const id = await app.quick();
  const peer = { ...created(id, null, 1), host: 'peer-host' };
  peerSnapshot.push(peer);
  let releaseRows = () => {};
  let releaseSnapshot = () => {};
  rowsGate = new Promise<void>((resolve) => (releaseRows = () => resolve()));
  await act(async () => native.listeners.get('river-pilot-rebase')!({ payload: null }));
  snapshotGate = new Promise<void>((resolve) => (releaseSnapshot = () => resolve()));
  await app.reply(peer);
  peerSnapshot.length = 0;
  await act(async () => {
    native.listeners.get('river-pilot-event')!({
      payload: { kind: 'threadDeleted', threadId: id },
    });
    releaseRows();
  });
  await act(async () => releaseSnapshot());
  await vi.waitFor(() => expect(sidebar()).toEqual(['loose']));
  await act(async () => {});
  expect(sidebar()).toEqual(['loose']);
});

it('an older peer read that lands after a bootstrap consumed a deletion brings nothing back', async () => {
  const app = await start([thread('loose', null, 0)], []);
  const id = await app.quick();
  const peer = { ...created(id, null, 1), host: 'peer-host' };
  peerSnapshot.push(peer);
  let releaseRows = () => {};
  let releaseSnapshot = () => {};
  await app.reply(peer);
  snapshotGate = new Promise<void>((resolve) => (releaseSnapshot = () => resolve()));
  await act(async () => native.listeners.get('river-pilot-resync')!({ payload: null }));
  snapshotGate = undefined;
  rowsGate = new Promise<void>((resolve) => (releaseRows = () => resolve()));
  await act(async () => native.listeners.get('river-pilot-rebase')!({ payload: null }));
  peerSnapshot.length = 0;
  await act(async () => {
    native.listeners.get('river-pilot-event')!({
      payload: { kind: 'threadDeleted', threadId: id },
    });
    releaseRows();
  });
  await vi.waitFor(() => expect(sidebar()).toEqual(['loose']));
  await act(async () => releaseSnapshot());
  expect(sidebar()).toEqual(['loose']);
});

it('a bootstrap a peer read supersedes still drops an answered local create its rows lack', async () => {
  const app = await start([thread('loose', null, 0)], []);
  const local = await app.quick();
  const remote = await app.quick();
  const snapshots = () =>
    native.invoke.mock.calls.filter(([command]) => command === 'snapshot').length;
  const before = snapshots();
  let releaseRows = () => {};
  rowsGate = new Promise<void>((resolve) => (releaseRows = () => resolve()));
  await app.reply(created(local, null, 1));
  await app.reply({ ...created(remote, null, 2), host: 'peer-host' });
  expect(snapshots(), "the bootstrap's snapshot and the peer read's").toBe(before + 2);
  await act(async () => releaseRows());
  await vi.waitFor(() => expect(sidebar()).toEqual(['loose']));
});

it('a local success that lands after a bootstrap lacking its thread reads the rows again', async () => {
  const app = await start([thread('loose', null, 0)], []);
  const id = await app.quick();
  const reads = () => native.invoke.mock.calls.filter(([command]) => command === 'rows').length;
  await act(async () => native.listeners.get('river-pilot-rebase')!({ payload: null }));
  await vi.waitFor(() => expect(reads()).toBe(2));
  expect(sidebar()).toEqual(['loose', id]);
  await app.reply(created(id, null, 1));
  await vi.waitFor(() => expect(reads()).toBe(3));
  await vi.waitFor(() => expect(sidebar()).toEqual(['loose']));
});

it('a create clicked during a bootstrap whose rows miss its deletion goes on the read its success asks for', async () => {
  const app = await start([thread('loose', null, 0)], []);
  let releaseRows = () => {};
  rowsGate = new Promise<void>((resolve) => (releaseRows = () => resolve()));
  await act(async () => native.listeners.get('river-pilot-rebase')!({ payload: null }));
  const id = await app.quick();
  await app.reply(created(id, null, 1));
  rowsGate = undefined;
  await act(async () => releaseRows());
  await vi.waitFor(() => expect(sidebar()).toEqual(['loose']));
});

it("a create's bootstrap keeps an edit still waiting on its host", async () => {
  const hosted = [thread('loose', null, 0), thread('kept', null, 1)];
  const app = await start(hosted, []);
  await act(async () => {
    container
      .querySelector('[data-thread="loose"]')!
      .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 20, clientY: 20 }));
  });
  const backlog = [
    ...container.querySelectorAll<HTMLButtonElement>('.context-menu [role="menuitem"]'),
  ].find((item) => item.textContent === 'Move to Backlog')!;
  await act(async () => backlog.click());
  expect(sidebar()).toEqual(['loose', 'kept']);
  await act(async () =>
    document.querySelector<HTMLButtonElement>('.placement-confirm .primary')!.click(),
  );
  expect(sidebar()).toEqual(['kept']);
  const reads = () => native.invoke.mock.calls.filter(([command]) => command === 'rows').length;
  const before = reads();
  const id = await app.quick();
  hosted.push(created(id, null, 2));
  await app.reply(created(id, null, 2));
  await vi.waitFor(() => expect(reads()).toBe(before + 1));
  await act(async () => {});
  expect(sidebar()).toEqual(['kept', id]);
});
