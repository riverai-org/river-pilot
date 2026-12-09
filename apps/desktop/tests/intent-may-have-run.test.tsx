// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { showToast } from '../src/Toast';
import { defaultConfig, type Config, type Thread, type ThreadDetails } from '../src/types';
import failedInside from './fixtures/failed-inside.json';

// The window's edits of a thread go one at a time until their host answers
// (`App`'s intent queue). An answer that the edit may have run sends it
// again, but only once something changes: a handler that fails partway
// every time must not run again and again.
//
// Only the window's boundary is replaced: every call reaches `invoke` the way
// the app sends it, through `api.ts` and `hostInvoke`, so a call the window
// holds back for an unconfirmed thread never shows up here.
const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
  chatgpt: { status: { signedIn: false, ready: false }, phase: null, error: '', act: vi.fn() },
  /** What the window's hello says its own code does (`windowCapabilities.json`). */
  capabilities: [] as string[],
}));
vi.mock('../src/windowCapabilities.json', () => ({ default: native.capabilities }));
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
vi.mock('../src/fullScreenPreference', () => ({ applyFullScreenPreference: async () => {} }));
// The launch is committed, so the composer takes typing and sends.
vi.mock('../src/compose', async (original) => ({
  ...(await original<typeof import('../src/compose')>()),
  launchCommitted: () => Promise.resolve(),
  useLaunchCommitted: () => true,
}));
// Surfaces these tests do not look at.
vi.mock('../src/RecordPane', () => ({ RecordPane: () => null }));
vi.mock('../src/StatusBar', () => ({ StatusBar: () => null }));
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

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((done, failed) => {
    resolve = done;
    reject = failed;
  });
  return { promise, resolve, reject };
}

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
  thread: thread(id),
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
      return { outstandingRequests: [], closable: [] };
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
  native.capabilities.splice(0, Infinity, 'parks_may_have_run');
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  // A refusal's note finds the thread's row by its id.
  vi.stubGlobal('CSS', { escape: (value: string) => value });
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
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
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

/**
 * What a host answers an `act` that failed inside it partway, as one whose
 * handler panicked does (`link::serve::may_have_run`), to a window whose
 * hello says it parks a call that may have run: it may have run. The daemon's
 * own test pins it (`tests/fixtures/README.md`).
 */
const failedPartway = (call: 'act') => failedInside.parks.replace(/^act /, `${call} `);

/** What a restarted host answers a call the link sent again, which it cannot tell ran. */
const repeated = (call: string) =>
  `${call} may have run before the link dropped, and this daemon can no longer tell; it was not run again`;

const connected = (rttMs: number) => ({ state: 'connected', host: 'devbox', rttMs });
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

it('sends an edit its host answers may have run once, and again only when something changes', async () => {
  await start();
  await link(connected(1));
  // Bounded only so a window that sends it again at once fails here,
  // rather than spinning for good.
  let failures = 0;
  actReply = (action) => {
    if (action.action === 'set_unread' && failures < 50) {
      failures += 1;
      throw failedPartway('act');
    }
    return {};
  };
  await threadAction('unread');
  await settle();
  expect(acts('set_unread'), 'sent again at once').toBe(1);
  // The link's samples, about one a second, change nothing.
  for (const rtt of [2, 3, 4]) await link(connected(rtt));
  await settle();
  expect(acts('set_unread'), 'sent again on a sample').toBe(1);
  // The link coming back does.
  await link(reconnecting);
  await link(connected(5));
  await settle();
  expect(acts('set_unread')).toBe(2);
  // So does a linked host's sync.
  await act(async () => native.listeners.get('river-pilot-peer-synced')!({ payload: { host: 'peer' } }));
  await settle();
  expect(acts('set_unread')).toBe(3);
  // And a new edit of the thread, behind which the first goes again.
  await threadAction('unread');
  await settle();
  expect(acts('set_unread')).toBe(4);
  // Each was the first edit: the second waits behind it, unsent.
  const sent = native.invoke.mock.calls
    .filter(
      ([command, args]) =>
        command === 'act' && (args?.action as { action: string }).action === 'set_unread',
    )
    .map(([, args]) => (args?.action as { unread: boolean }).unread);
  expect(sent).toEqual([true, true, true, true]);
});

it('sends an edit again at once when its link dropped and came back while it was out', async () => {
  await start();
  await link(connected(1));
  const first = deferred<unknown>();
  let calls = 0;
  actReply = (action) => {
    if (action.action !== 'set_unread') return {};
    calls += 1;
    return calls === 1 ? first.promise : {};
  };
  await threadAction('unread');
  await settle();
  expect(acts('set_unread')).toBe(1);
  // The link drops and comes back while the edit is out; the restarted host
  // refuses the copy the link sent again, which it can no longer tell ran.
  await link(reconnecting);
  await link(connected(2));
  await act(async () => first.reject(repeated('act')));
  await settle();
  expect(acts('set_unread')).toBe(2);
  // Answered: nothing more goes.
  await link(connected(3));
  await settle();
  expect(acts('set_unread')).toBe(2);
});

it('sends an edit again once its link is back when the host said it may have run before then', async () => {
  await start();
  await link(connected(1));
  const first = deferred<unknown>();
  let calls = 0;
  actReply = (action) => {
    if (action.action !== 'set_unread') return {};
    calls += 1;
    return calls === 1 ? first.promise : {};
  };
  await threadAction('unread');
  await settle();
  // The answer lands before the window sees its link back.
  await link(reconnecting);
  await act(async () => first.reject(repeated('act')));
  await settle();
  expect(acts('set_unread')).toBe(1);
  await link(connected(2));
  await settle();
  expect(acts('set_unread')).toBe(2);
});

/**
 * The window's link drops and comes back in one batch: React renders the two
 * states as one, so no render ever shows the link away.
 */
async function bounce(rttMs: number) {
  await act(async () => {
    const attach = native.listeners.get('river-pilot-attach')!;
    attach({ payload: reconnecting });
    attach({ payload: connected(rttMs) });
  });
  await act(async () => {});
}

it('sends a parked edit once more when its link drops and comes back in one render', async () => {
  await start();
  await link(connected(1));
  // The host restarted and cannot tell whether the first ran; every later
  // one fails partway, so the edit goes once per change and no more.
  let calls = 0;
  actReply = (action) => {
    if (action.action !== 'set_unread') return {};
    calls += 1;
    if (calls > 50) return {};
    throw calls === 1 ? repeated('act') : failedPartway('act');
  };
  await threadAction('unread');
  await settle();
  expect(acts('set_unread')).toBe(1);
  await bounce(2);
  await settle();
  expect(acts('set_unread'), 'not sent again after a reconnect rendered as one state').toBe(2);
  for (const rtt of [3, 4, 5]) await link(connected(rtt));
  await settle();
  expect(acts('set_unread'), 'sent again on a sample').toBe(2);
});

it('sends an edit in flight again at once when its link drops and comes back in one render', async () => {
  await start();
  await link(connected(1));
  const first = deferred<unknown>();
  let calls = 0;
  actReply = (action) => {
    if (action.action !== 'set_unread') return {};
    calls += 1;
    if (calls === 1) return first.promise;
    if (calls > 50) return {};
    throw failedPartway('act');
  };
  await threadAction('unread');
  await settle();
  expect(acts('set_unread')).toBe(1);
  await bounce(2);
  await act(async () => first.reject(repeated('act')));
  await settle();
  expect(acts('set_unread'), 'not sent again after a reconnect rendered as one state').toBe(2);
  for (const rtt of [3, 4, 5]) await link(connected(rtt));
  await settle();
  expect(acts('set_unread'), 'sent again on a sample').toBe(2);
});

// A window whose hello does not say it parks a call that may have run, as
// one from before parking: its edit queue sends again at once an edit its
// host answers may have run. A daemon tells such a window that a call that
// failed inside it failed, never that it may have run, so the edit goes
// once; told it may have run, it would go again and again.

it('sends once an edit that failed inside its host, from a window that does not park', async () => {
  native.capabilities.splice(0, Infinity);
  await start();
  await link(connected(1));
  // Bounded only so a window that sends it again at once fails here,
  // rather than spinning for good.
  let failures = 0;
  actReply = (action) => {
    if (action.action === 'set_unread' && failures < 50) {
      failures += 1;
      throw failedInside.doesNotPark;
    }
    return {};
  };
  await threadAction('unread');
  await settle();
  expect(acts('set_unread'), 'sent again and again').toBe(1);
  // Refused: shown as one, and not sent again on a reconnect.
  expect(showToast).toHaveBeenCalledTimes(1);
  await link(reconnecting);
  await link(connected(2));
  await settle();
  expect(acts('set_unread')).toBe(1);
});

it('sends again at once, from a window that does not park, an edit its link dropped', async () => {
  native.capabilities.splice(0, Infinity);
  await start();
  await link(connected(1));
  let calls = 0;
  actReply = (action) => {
    if (action.action !== 'set_unread') return {};
    calls += 1;
    if (calls === 1) throw repeated('act');
    return {};
  };
  await threadAction('unread');
  await settle();
  // A dropped link's answer is the same for every window: such a window
  // sends the edit again at once, as a new call, which its host runs.
  expect(acts('set_unread')).toBe(2);
});
