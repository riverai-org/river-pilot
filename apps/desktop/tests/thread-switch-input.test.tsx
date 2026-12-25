// @vitest-environment jsdom
/**
 * From the moment the sidebar highlights a thread, the chat pane on screen is that thread's:
 * what is typed and sent, Stop, and the menu bar's Thread menu all act on it, never on the
 * thread shown before. The window commits the highlight and the pane together, in the click's
 * own update, so nothing a person does after seeing the highlight can reach the old thread.
 *
 * Each case clicks a sidebar row and acts before React gets another task: it lets only the
 * click's own microtasks run, as a person typing the next key cannot outrun the click's
 * commit. A pane deferred to a later render (a transition) still shows the old thread then.
 *
 * The real window on a fake host.
 */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { defaultConfig, type Config, type Thread, type ThreadDetails } from '../src/types';

const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
  chatgpt: { status: { signedIn: false, ready: false }, phase: null, error: '', act: vi.fn() },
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
  useDesktopVendorSignIns: () => undefined,
}));
vi.mock('../src/UpdateControls', () => ({
  useUpdates: () => ({ status: null, open: false }),
  UpdateDialog: () => null,
}));

let container: HTMLDivElement;
let root: Root;
let threads: Thread[] = [];
let config: Config;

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
  thread: threads.find((t) => t.id === id) ?? thread(id),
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

function respond(command: string, args: Record<string, unknown> = {}): unknown {
  switch (command) {
    case 'snapshot':
      return {
        warps: [],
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
        entries: threads.map((t) => ({
          tbl: 'threads',
          key: t.id,
          thread: t.id,
          seq: 1,
          row: { id: t.id, body: t },
        })),
        through: 1,
      };
    case 'tail_from':
      return Promise.resolve();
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
    case 'page_preview_delete_thread':
      return null;
    case 'act':
      return {};
    case 'workflow':
      switch (args.operation) {
        case 'details':
          return details(String(args.threadId));
        case 'pr_index':
          return { prs: [], threads: [] };
        case 'projects':
        case 'import_candidates':
          return [];
        case 'project_root':
          return { root: '/tmp/project', name: 'project' };
        case 'worktrees':
          throw new Error('not a git repository');
        case 'workspace':
          return null;
        default:
          throw new Error(`Unexpected workflow call: ${String(args.operation)}`);
      }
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

const composer = () =>
  container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
const sendButton = () => container.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!;
const selectedRow = () =>
  container.querySelector<HTMLElement>('.thread-row.selected')?.dataset.thread;
const sends = () =>
  native.invoke.mock.calls
    .filter(([command]) => command === 'compose_send')
    .map(([, args]) => (args as { message: { threadId: string; prompt: string } }).message);
const actions = (name: string) =>
  native.invoke.mock.calls
    .filter(
      ([command, args]) =>
        command === 'act' && (args?.action as { action: string }).action === name,
    )
    .map(([, args]) => (args?.action as { id: string }).id);

/**
 * Runs `steps` the way a person does right after a click: as plain DOM events, with only
 * microtasks between them, so React renders nothing it deferred to a later task. Then lets the
 * window settle.
 */
async function rightAway(steps: () => Promise<void>) {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', false);
  try {
    await steps();
  } finally {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  }
  await act(async () => {});
  await act(async () => {});
}

/** Lets the microtasks the last event queued run: React's commit of a click's update. */
const microtasks = async () => {
  for (let i = 0; i < 5; i++) await Promise.resolve();
};

async function click(id: string) {
  container.querySelector<HTMLElement>(`.thread-row[data-thread="${id}"] .thread-select`)!.click();
  await microtasks();
}

async function type(value: string) {
  const input = composer();
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  input.dispatchEvent(new Event('beforeinput', { bubbles: true, cancelable: true }));
  setter.call(input, value);
  input.setSelectionRange(value.length, value.length);
  input.dispatchEvent(new Event('input', { bubbles: true }));
  await microtasks();
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  sessionStorage.clear();
  const storage = new Map([['river-pilot-selected', 'first']]);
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
  threads = [
    thread('first', { position: 0 }),
    thread('second', { position: 1 }),
    thread('third', { position: 2 }),
  ];
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  native.listeners.clear();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it('sends what is typed right after a click to the highlighted thread, with the Send button', async () => {
  await start();
  expect(selectedRow()).toBe('first');
  await rightAway(async () => {
    await click('second');
    expect(selectedRow()).toBe('second');
    await type('For the second thread');
    sendButton().click();
    await microtasks();
  });
  expect(sends()).toEqual([
    expect.objectContaining({ threadId: 'second', prompt: 'For the second thread' }),
  ]);
});

it('sends what is typed right after a click to the highlighted thread, with Enter', async () => {
  await start();
  await rightAway(async () => {
    await click('second');
    await type('Enter goes here');
    composer().dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
    await microtasks();
  });
  expect(sends()).toEqual([
    expect.objectContaining({ threadId: 'second', prompt: 'Enter goes here' }),
  ]);
});

it('sends to the last of two quick clicks', async () => {
  await start();
  await rightAway(async () => {
    await click('second');
    await click('third');
    expect(selectedRow()).toBe('third');
    await type('For the third thread');
    sendButton().click();
    await microtasks();
  });
  expect(sends()).toEqual([
    expect.objectContaining({ threadId: 'third', prompt: 'For the third thread' }),
  ]);
});

it('stops the highlighted thread’s turn, not the one shown before', async () => {
  threads = [
    thread('first', { position: 0, status: 'running' }),
    thread('second', { position: 1, status: 'running' }),
  ];
  await start();
  await rightAway(async () => {
    await click('second');
    container.querySelector<HTMLButtonElement>('button[aria-label="Stop"]')!.click();
    await microtasks();
  });
  expect(actions('stop')).toEqual(['second']);
});

it('runs the menu bar’s Thread menu on the highlighted thread', async () => {
  await start();
  await rightAway(async () => {
    await click('second');
    native.listeners.get('river-pilot-thread-action')!({ payload: 'unread' });
    await microtasks();
  });
  expect(actions('set_unread')).toEqual(['second']);
});

/** Animation frames the test runs itself, so nothing lands between two of its steps. */
function holdFrames() {
  const frames = new Map<number, FrameRequestCallback>();
  let next = 0;
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
    frames.set(++next, callback);
    return next;
  });
  vi.stubGlobal('cancelAnimationFrame', (id: number) => frames.delete(id));
  return async () =>
    act(async () => {
      const due = [...frames.values()];
      frames.clear();
      for (const callback of due) callback(performance.now());
    });
}

const rows = (seq: number, entries: Record<string, unknown>[]) =>
  native.listeners.get('river-pilot-rows')!({ payload: { entries, through: seq } });
const itemRow = (seq: number, threadId: string, body: Record<string, unknown>) => ({
  tbl: 'items',
  key: JSON.stringify([threadId, body.id]),
  thread: threadId,
  seq,
  row: { thread_id: threadId, id: body.id, seq, body: { threadId, text: '', seq, ...body } },
});
const threadRow = (seq: number, id: string, patch: Partial<Thread>) => ({
  tbl: 'threads',
  key: id,
  thread: id,
  seq,
  row: { id, body: { ...threads.find((t) => t.id === id)!, ...patch } },
});
const status = (id: string) =>
  container.querySelector(`[data-thread="${id}"]`)?.getAttribute('data-status');

it('shows a running call of the thread on screen in the render that shows its thread running', async () => {
  await start();
  holdFrames();
  const call = 'call-1';
  await act(async () =>
    rows(102, [
      itemRow(101, 'first', { id: call, kind: 'tool', state: 'running' }),
      threadRow(102, 'first', { status: 'running', runningTools: [call] }),
    ]),
  );
  // No frame has run: the call and its thread's status show together.
  expect(
    container.querySelector(`[data-scroll-items~="${call}"], [data-item-id="${call}"]`),
  ).not.toBeNull();
  expect(status('first')).toBe('running');
});

it('still shows a batch for threads off screen with the next frame', async () => {
  await start();
  const frame = holdFrames();
  await act(async () =>
    rows(202, [
      itemRow(201, 'second', { id: 'call-2', kind: 'tool', state: 'running' }),
      threadRow(202, 'second', { status: 'running', runningTools: ['call-2'] }),
    ]),
  );
  expect(status('second')).toBe('idle');
  await frame();
  expect(status('second')).toBe('running');
});
