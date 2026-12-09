// @vitest-environment jsdom
import { act, useLayoutEffect } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import type { AttachState } from '../src/HostChip';
import { linkReturns } from '../src/linkEpoch';
import { LINK_PREFIX } from '../src/linkError';
import { defaultConfig, type Config, type Thread, type ThreadDetails } from '../src/types';

// What the window does when its link comes back: retry its closes at once,
// settle the edits that wait on a `hubRev` its daemon no longer counts, and
// clear the error line reported while the link was away. Each runs once per
// return of the link (`linkReturns`), counted as the link's states arrive,
// so a drop and a return React renders as one connected state still run it.
//
// Only the window's boundary is replaced: every call reaches `invoke` the way
// the app sends it, through `api.ts` and `hostInvoke`, so a call the window
// holds back for an unconfirmed thread never shows up here.
const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
  /** Called as the status bar commits a new link state, before passive effects run. */
  onStatusCommit: undefined as undefined | ((attach: AttachState) => void),
  chatgpt: { status: { signedIn: false, ready: false }, phase: null, error: '', act: vi.fn() },
  /** The drag a pointer on a sidebar row last began (`sidebarDrag`). */
  drag: undefined as
    | undefined
    | {
        pinnedWarp?: string;
        prepare?(): void;
        drop(target: { after: string | null; ahead: string | null; warp: string | null }): unknown;
      },
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: native.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, callback: (event: { payload: unknown }) => void) => {
    const earlier = native.listeners.get(name);
    native.listeners.set(
      name,
      earlier
        ? (event) => {
            earlier(event);
            callback(event);
          }
        : callback,
    );
    return () => native.listeners.delete(name);
  }),
  emit: vi.fn(async () => {}),
}));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({}) }));
vi.mock('@tauri-apps/api/webview', () => ({
  getCurrentWebview: () => ({ setZoom: vi.fn(async () => {}) }),
}));
vi.mock('@tauri-apps/plugin-clipboard-manager', () => ({ writeText: vi.fn(async () => {}) }));
vi.mock('../src/windowWatch', () => ({ watchWindowFit: () => () => {} }));
// A drag is dropped where a test says, without pointer moves to lay out.
vi.mock('../src/sidebarDrag', () => ({
  dragSidebar: (options: typeof native.drag) => {
    native.drag = options;
    return { active: () => true, cancel() {}, dispose() {} };
  },
}));
vi.mock('../src/fullScreenPreference', () => ({ applyFullScreenPreference: async () => {} }));
// The launch is committed, so the composer takes typing and sends.
vi.mock('../src/compose', async (original) => ({
  ...(await original<typeof import('../src/compose')>()),
  launchCommitted: () => Promise.resolve(),
  useLaunchCommitted: () => true,
}));
// Surfaces these tests do not look at.
vi.mock('../src/RecordPane', () => ({ RecordPane: () => null }));
vi.mock('../src/StatusBar', () => ({
  StatusBar: ({ attach }: { attach: AttachState }) => {
    useLayoutEffect(() => {
      native.onStatusCommit?.(attach);
    }, [attach]);
    return null;
  },
}));
vi.mock('../src/Toast', () => ({ Toast: () => null, showToast: vi.fn() }));
vi.mock('../src/AppliedThemeMode', () => ({ AppliedThemeMode: () => null }));
vi.mock('../src/ChatgptControls', () => ({
  useChatgpt: () => native.chatgpt,
  useSignIn: () => native.chatgpt,
  useChatgptOffered: () => false,
}));
vi.mock('../src/UpdateControls', () => ({
  useUpdates: () => ({ status: null, open: false }),
  UpdateDialog: () => null,
}));

let container: HTMLDivElement;
let root: Root;
/** Threads the host made after startup; every later rows read holds them. */
const hosted: Thread[] = [];
/** The host's warps. */
const hostedWarps: { id: string; name: string; color: number }[] = [];
let config: Config;
/** What `tail_from` waits for; the bootstrap's warm-up runs after it. */
let tail: Promise<unknown>;
/** The host's answer to a `create`, by default made at once. */
let create: (id: string) => Promise<Thread>;
/** The host's answer to an `act`, by default made at once. */
let actReply: (action: { action: string; id?: string }) => unknown;
/** The threads the host says may close unused. */
let closable: string[];
/** The cards the app raised before the window listened (`app_notices`). */
let raisedBefore: { title: string; text: string }[];

function thread(id: string, patch: Partial<Thread> = {}): Thread {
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
    ...patch,
  };
}

const details = (id: string): ThreadDetails => ({
  thread: hosted.find((t) => t.id === id) ?? thread(id),
  workspaces: [],
  milestones: [],
  prs: [],
  journal: [],
  stats: {
    edits: 0,
    added: 0,
    removed: 0,
    files: [],
    usage: null,
    context: null,
    commands: 0,
    skillsRead: [],
    head: null,
  },
});

const rowEntry = (t: Thread, seq = 1) => ({
  tbl: 'threads',
  key: t.id,
  thread: t.id,
  seq,
  row: { id: t.id, body: t },
});

function workflowReply(threadId: string, operation: string): unknown {
  switch (operation) {
    case 'create':
      return create(threadId);
    case 'details':
      return details(threadId);
    case 'export':
      return { transcript: `/exports/${threadId}.md`, record: `/exports/${threadId}.json` };
    case 'pr_index':
      return { prs: [], threads: [] };
    case 'workspace':
      return null;
    default:
      throw new Error(`Unexpected workflow call: ${operation}`);
  }
}

function respond(command: string, args: Record<string, unknown> = {}): unknown {
  switch (command) {
    case 'app_notices':
      return raisedBefore;
    case 'snapshot':
      return {
        warps: hostedWarps,
        welcome: { threadId: null, dismissed: true },
        config,
        configPath: '/tmp/config.toml',
        home: '/tmp',
        project: null,
        launchThreads: null,
        error: null,
      };
    case 'rows':
      return {
        entries: [
          ...[thread('selected'), thread('other'), ...hosted].map((t) => rowEntry(t)),
          ...hostedWarps.map((warp) => ({
            tbl: 'warps',
            key: warp.id,
            thread: null,
            seq: 1,
            row: { id: warp.id, body: warp },
          })),
        ],
        through: 1,
      };
    case 'tail_from':
      return tail;
    case 'views':
      return { outstandingRequests: [], closable };
    case 'transcript_page':
      return { threadId: args.threadId, items: [], before: null };
    case 'compose_send':
    case 'compose_save_draft':
      return true;
    case 'frontend_loaded':
    case 'attach_resumed':
    case 'attach_sync_progress':
    case 'attach_badge':
    case 'set_tray_state':
    case 'set_menu_keys':
    case 'set_thread_menu':
      return null;
    case 'act':
      return actReply(args.action as { action: string; id?: string });
    case 'workflow':
      return workflowReply(String(args.threadId), String(args.operation));
    case 'backend':
      if (args.method === 'hosts')
        return {
          self: { id: 'self', name: 'ada-mbp' },
          hosts: [],
          config: { defaultHost: '', hosts: [] },
        };
      if (args.method === 'context') return { docs: [], skills: [], invalidSkills: [] };
      if (args.method === 'models') return { models: [], errors: [] };
      if (args.method === 'daily_moments') return [];
      throw new Error(`Unexpected backend call: ${String(args.method)}`);
    default:
      throw new Error(`Unexpected IPC command: ${command}`);
  }
}

async function start() {
  native.invoke.mockImplementation(async (command, args) => respond(command, args));
  await act(async () => root.render(<App />));
  await act(async () => {});
}

/** Runs the menu bar's Thread menu item `id` on the thread on screen. */
async function threadAction(id: string) {
  await act(async () => native.listeners.get('river-pilot-thread-action')!({ payload: id }));
  await act(async () => {});
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  sessionStorage.clear();
  const storage = new Map([['river-pilot-selected', 'selected']]);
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
  config = { ...defaultConfig, defaultWorkspace: '/tmp/project' };
  tail = Promise.resolve();
  create = async (id) => {
    const made = thread(id, { title: 'New thread', untitled: true });
    hosted.push(made);
    return made;
  };
  actReply = () => ({});
  closable = [];
  raisedBefore = [];
  native.drag = undefined;
  native.onStatusCommit = undefined;
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  vi.useRealTimers();
  await act(async () => root.unmount());
  container.remove();
  native.listeners.clear();
  hosted.length = 0;
  hostedWarps.length = 0;
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

/** Calls that reached the host asking `action` of thread `id`. */
const acts = (action: string, id = 'selected') =>
  native.invoke.mock.calls.filter(
    ([command, args]) =>
      command === 'act' &&
      (args?.action as { action: string; id?: string }).action === action &&
      (args?.action as { id?: string }).id === id,
  ).length;

/** The window's link up to a daemon that lists `capabilities` in its hello. */
const connected = (rttMs: number, capabilities = ['hub_rev']) => ({
  state: 'connected',
  host: 'devbox',
  rttMs,
  daemon: { host: 'devbox', name: 'devbox', version: '1', capabilities },
});
const reconnecting = {
  state: 'reconnecting',
  host: 'devbox',
  since: '2026-11-26T19:00:00Z',
  attempts: 1,
  error: 'the link dropped',
};

/** The window's link to its host is now `state`. */
async function link(state: unknown) {
  await act(async () => native.listeners.get('river-pilot-attach')!({ payload: state }));
  await act(async () => {});
}

/** Lets every call the window has made settle, and every answer land. */
async function settle() {
  for (let i = 0; i < 20; i++) await act(async () => {});
}

/**
 * The window's link drops and comes back in one batch: React renders the two
 * states as one, so no render ever shows the link away.
 */
async function bounce(rttMs: number, capabilities?: string[]) {
  await act(async () => {
    const attach = native.listeners.get('river-pilot-attach')!;
    attach({ payload: reconnecting });
    attach({ payload: connected(rttMs, capabilities) });
  });
  await act(async () => {});
}

it('sends a close its dropped link left unanswered again at once when the link comes back in one render', async () => {
  closable = ['selected'];
  await start();
  await link(connected(1));
  // The backoff's timer holds still: only the link's return sends it again.
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  let closes = 0;
  actReply = (action) => {
    if (action.action !== 'close_thread') return {};
    closes += 1;
    if (closes === 1) throw `${LINK_PREFIX}the link dropped`;
    return {};
  };
  await threadAction('close_unused');
  await settle();
  expect(acts('close_thread')).toBe(1);
  await bounce(2);
  await settle();
  expect(acts('close_thread'), 'not sent again after a reconnect rendered as one state').toBe(2);
  // Answered: its backoff sends nothing more.
  await act(async () => vi.advanceTimersByTimeAsync(20_000));
  await settle();
  expect(acts('close_thread')).toBe(2);
});

it('settles a move waiting on a hubRev when the link comes back in one render to a daemon that counts none', async () => {
  await start();
  // A daemon that counts hub revisions.
  await link(connected(1, ['hub_rev']));
  vi.useFakeTimers({ toFake: ['Date'] });
  // It answers the move with the row it will send: owner rev 1, hub rev 5.
  actReply = (action) =>
    action.action === 'move_thread' ? [thread('selected', { position: 1, rev: 1, hubRev: 5 })] : {};
  const row = () => container.querySelector<HTMLElement>('.thread-row[data-thread="selected"]')!;
  await act(async () =>
    row().dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 })),
  );
  await act(async () => native.drag!.drop({ after: 'other', ahead: null, warp: null }));
  await settle();
  expect(acts('move_thread')).toBe(1);
  // The link drops and comes back, in one render, to a build before hub
  // revisions, whose rows never name one: the move's row never comes.
  await bounce(2, []);
  await act(async () =>
    native.listeners.get('river-pilot-rows')!({
      payload: { entries: [rowEntry(thread('selected', { position: 1, rev: 2 }), 2)], through: 2 },
    }),
  );
  await settle();
  // Past the wait after which an edit not settled reads as unconfirmed.
  vi.setSystemTime(Date.now() + 31_000);
  await link(connected(3, []));
  expect(row().dataset.unconfirmed, 'still waiting after a reconnect rendered as one state').toBe(
    undefined,
  );
});

it('settles with the capabilities of the render that saw a return arriving between a commit and its effects', async () => {
  await start();
  await link(connected(1));
  vi.useFakeTimers({ toFake: ['Date'] });
  // The daemon counts hub revisions and answers the move: owner rev 1, hub rev 5.
  actReply = (action) =>
    action.action === 'move_thread' ? [thread('selected', { position: 1, rev: 1, hubRev: 5 })] : {};
  const row = () => container.querySelector<HTMLElement>('.thread-row[data-thread="selected"]')!;
  await act(async () =>
    row().dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 })),
  );
  await act(async () => native.drag!.drop({ after: 'other', ahead: null, warp: null }));
  await settle();
  const before = linkReturns();
  // A plain sample commits; before its effects run, the link drops and comes
  // back to a daemon that counts no hub revisions.
  let delivered!: () => void;
  const returned = new Promise<void>((resolve) => {
    delivered = resolve;
  });
  native.onStatusCommit = (attach) => {
    if (attach.state !== 'connected' || attach.rttMs !== 2) return;
    native.onStatusCommit = undefined;
    queueMicrotask(() => {
      const hear = native.listeners.get('river-pilot-attach')!;
      hear({ payload: reconnecting });
      hear({ payload: connected(3, []) });
      delivered();
    });
  };
  // Without act, so React's own scheduler runs commit, microtasks, then effects.
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', false);
  native.listeners.get('river-pilot-attach')!({ payload: connected(2) });
  await returned;
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  await settle();
  await act(async () =>
    native.listeners.get('river-pilot-rows')!({
      payload: { entries: [rowEntry(thread('selected', { position: 1, rev: 2 }), 2)], through: 2 },
    }),
  );
  vi.setSystemTime(Date.now() + 31_000);
  await link(connected(4, []));
  expect(linkReturns()).toBe(before + 1);
  expect(
    row().dataset.unconfirmed,
    'the return was taken by an effect with the old capabilities',
  ).toBeUndefined();
});

it('shows a card the app raised before the window listened, and one it raises later, once each until dismissed', async () => {
  const storage = "River Pilot could not keep this window's storage";
  raisedBefore = [{ title: storage, text: '/data/webview-id is damaged.' }];
  await start();
  const card = (title: string) => container.querySelectorAll(`.notice-card[aria-label="${title}"]`);
  expect(card(storage)).toHaveLength(1);
  expect(card(storage)[0].textContent).toContain('/data/webview-id is damaged.');
  const later = 'The river-pilot command opens another app';
  const raise = () =>
    act(async () =>
      native.listeners.get('river-pilot-app-notice')!({
        payload: { title: later, text: 'Delete it.' },
      }),
    );
  await raise();
  await raise();
  expect(card(later)).toHaveLength(1);
  const dismiss = [...card(storage)[0].querySelectorAll('button')].find(
    (button) => button.textContent === 'Dismiss',
  )!;
  await act(async () => dismiss.click());
  expect(card(storage)).toHaveLength(0);
  expect(card(later)).toHaveLength(1);
  // Only the window holds them: its daemon is never asked to dismiss one.
  expect(
    native.invoke.mock.calls.some(
      ([command, args]) =>
        command === 'act' && (args?.action as { action: string }).action === 'dismiss_notice',
    ),
  ).toBe(false);
});

it('shows Shortcuts not applied while keybindings.toml has entries that do not apply, and drops it once fixed', async () => {
  config = {
    ...config,
    keybindings: { bindings: {}, errors: ['keybindings.toml:3: unknown action "fly"'] },
  };
  await start();
  const cards = () =>
    container.querySelectorAll('.notice-card[aria-label="Shortcuts not applied"]');
  expect(cards()).toHaveLength(1);
  expect(cards()[0].textContent).toContain('Settings → Keyboard');
  // The card names no entry: the details are in Settings and the debug log.
  expect(cards()[0].textContent).not.toContain('fly');
  // The same errors again raise no second card.
  await act(async () =>
    native.listeners.get('river-pilot-config')!({
      payload: {
        ...config,
        keybindings: { bindings: {}, errors: ['keybindings.toml:3: unknown action "fly"'] },
      },
    }),
  );
  expect(cards()).toHaveLength(1);
  // Fixed: the card goes.
  await act(async () =>
    native.listeners.get('river-pilot-config')!({
      payload: { ...config, keybindings: { bindings: {}, errors: [] } },
    }),
  );
  expect(cards()).toHaveLength(0);
});

it('lets a delegate thread reorder within its warp while keeping its warp pinned', async () => {
  hostedWarps.push(
    { id: 'build', name: 'Build', color: 0 },
    { id: 'staff', name: 'Staff', color: 1 },
  );
  hosted.push(
    thread('janitor', { title: 'Janitor', warp: 'staff', position: 2 }),
    thread('worker', { title: 'Worker', warp: 'build', position: 3 }),
    thread('cos', { title: 'Chief of Staff', warp: 'staff', position: 4, delegate: true }),
  );
  await start();
  const row = () => container.querySelector<HTMLElement>('.thread-row[data-thread="cos"]')!;
  await act(async () => row().querySelector<HTMLElement>('.thread-select')!.click());
  await act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'ArrowUp',
        ctrlKey: true,
        shiftKey: true,
        bubbles: true,
      }),
    );
  });
  const moves = () =>
    native.invoke.mock.calls.filter(
      ([command, args]) =>
        command === 'act' && (args?.action as { action: string }).action === 'move_thread',
    );
  expect(moves()).toHaveLength(1);
  expect(moves()[0][1]?.action).toEqual({
    action: 'move_thread',
    id: 'cos',
    position: 2,
    warp: 'staff',
  });
  await act(async () =>
    row().dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 })),
  );
  expect(native.drag?.pinnedWarp).toBe('staff');
  await act(async () => native.drag!.drop({ after: null, ahead: 'janitor', warp: null }));
  expect(moves()).toHaveLength(2);
  expect(moves()[1][1]?.action).toEqual({
    action: 'move_thread',
    id: 'cos',
    position: 2,
    warp: 'staff',
  });
  await act(async () =>
    native.listeners.get('river-pilot-rows')!({
      payload: {
        entries: [
          rowEntry(
            thread('cos', { title: 'Chief of Staff', warp: 'staff', position: 2, delegate: true }),
            2,
          ),
          rowEntry(thread('janitor', { title: 'Janitor', warp: 'staff', position: 4 }), 2),
        ],
        through: 2,
      },
    }),
  );
  await act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'ArrowUp',
        ctrlKey: true,
        shiftKey: true,
        bubbles: true,
      }),
    );
  });
  expect(moves()).toHaveLength(2);
});

it('preserves warp without group pinning on backlogged delegates and never drags a pinned split partner across warps', async () => {
  vi.useFakeTimers();
  hostedWarps.push(
    { id: 'build', name: 'Build', color: 0 },
    { id: 'staff', name: 'Staff', color: 1 },
  );
  hosted.push(
    thread('worker', { title: 'Worker', warp: 'build', position: 2 }),
    thread('cos', { title: 'Chief of Staff', warp: 'staff', position: 3, delegate: true }),
    thread('parked', { title: 'Parked', placement: 'backlog', warp: null, position: 0 }),
    thread('legacy', {
      title: 'Legacy CoS',
      placement: 'backlog',
      warp: 'staff',
      position: 1,
      delegate: true,
    }),
  );
  await start();
  const workerRow = () =>
    container.querySelector<HTMLElement>('.thread-row[data-thread="worker"]')!;
  await act(async () => workerRow().querySelector<HTMLElement>('.thread-select')!.click());
  await act(async () => {
    container
      .querySelector<HTMLElement>('.thread-row[data-thread="cos"]')!
      .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 10, clientY: 10 }));
  });
  const splitItem = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
    (item) => item.textContent?.includes('Open side by side'),
  )!;
  await act(async () => splitItem.click());
  const leftPill = container.querySelector<HTMLElement>('.split-pill[data-pill-thread="worker"]')!;
  await act(async () =>
    leftPill.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 })),
  );
  await act(async () => {
    native.drag!.prepare?.();
    await native.drag!.drop({ after: null, ahead: 'selected', warp: 'build' });
  });
  await act(async () => {
    vi.advanceTimersByTime(500);
  });
  const moves = () =>
    native.invoke.mock.calls.filter(
      ([command, args]) =>
        command === 'act' && (args?.action as { action: string }).action === 'move_thread',
    );
  expect(moves().map(([, args]) => (args?.action as { id: string }).id)).toEqual(['worker']);
  const backlogToggle = [...container.querySelectorAll<HTMLButtonElement>('button')].find((btn) =>
    btn.textContent?.includes('Backlog'),
  )!;
  await act(async () => backlogToggle.click());
  const legacyRow = container.querySelector<HTMLElement>('.thread-row[data-thread="legacy"]')!;
  await act(async () => legacyRow.querySelector<HTMLElement>('.thread-select')!.click());
  await act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'ArrowUp',
        ctrlKey: true,
        shiftKey: true,
        bubbles: true,
      }),
    );
  });
  expect(moves()).toHaveLength(2);
  expect(moves()[1][1]?.action).toEqual({
    action: 'move_thread',
    id: 'legacy',
    position: 0,
    warp: 'staff',
  });
  await act(async () =>
    legacyRow.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 })),
  );
  expect(native.drag?.pinnedWarp).toBeUndefined();
  await act(async () => native.drag!.drop({ after: 'parked', ahead: null, warp: null }));
  expect(moves()).toHaveLength(3);
  expect(moves()[2][1]?.action).toMatchObject({
    action: 'move_thread',
    id: 'legacy',
    warp: 'staff',
  });
});
