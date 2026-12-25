// @vitest-environment jsdom
import { act, useLayoutEffect } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { flushDrafts } from '../src/composerDrafts';
import type { AttachState } from '../src/HostChip';
import { linkReturns } from '../src/linkEpoch';
import { LINK_PREFIX } from '../src/linkError';
import { loadDeferred } from '../src/state';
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
        split(target: string): void;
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
vi.mock('../src/windowWatch', () => ({
  watchWindowFit: () => () => {},
  watchWindow: () => () => {},
}));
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
vi.mock('../src/RecordPane', () => ({
  RecordPane: ({ openWarp }: { openWarp(id: string): void }) => (
    <button data-warp-link onClick={() => openWarp('elsewhere')}>
      Elsewhere
    </button>
  ),
}));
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
    case 'execute_edit_command':
    case 'page_preview_delete_thread':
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
  delete document.documentElement.dataset.customHeader;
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

const composer = () =>
  container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;

it('keeps Undo with the composer when keyboard navigation focuses the Edit menu', async () => {
  document.documentElement.dataset.customHeader = '';
  await start();
  await link(connected(1, ['placement_undo']));
  actReply = () => thread('other', { placement: 'retired' });
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[aria-label="Retire other"]')!.click(),
  );
  expect(acts('place_with_undo', 'other')).toBe(1);
  const edit = [...container.querySelectorAll<HTMLButtonElement>('.custom-menu-trigger')].find(
    (trigger) => trigger.textContent === 'Edit',
  )!;
  const key = (key: string) =>
    act(async () => {
      document.activeElement!.dispatchEvent(
        new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }),
      );
    });
  await act(async () => composer().focus());
  await act(async () => {
    edit.click();
    // WebKit can focus the trigger after delivering its click.
    edit.focus();
  });
  await key('ArrowDown');
  expect(document.activeElement).toBe(document.querySelector('.custom-header-menu'));
  await key('Enter');
  expect(acts('undo_placement', 'other')).toBe(0);
  expect(native.invoke).toHaveBeenCalledWith('execute_edit_command', { command: 'undo' });
  expect(document.activeElement).toBe(composer());
  // The same gesture from a non-editor can still undo the move.
  await act(async () => composer().blur());
  await act(async () => edit.click());
  await key('ArrowDown');
  await key('Enter');
  expect(acts('undo_placement', 'other')).toBe(1);
});

const nextFrame = () =>
  vi.isFakeTimers()
    ? Promise.resolve(vi.advanceTimersToNextFrame())
    : new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
const publishRows = (seq: number, ...threads: Thread[]) =>
  act(async () => {
    native.listeners.get('river-pilot-rows')!({
      payload: { entries: threads.map((t) => rowEntry(t, seq)), through: seq },
    });
    await nextFrame();
  });
const selected = () => localStorage.getItem('river-pilot-selected');
const pills = () => container.querySelectorAll('.split-pill').length;
const click = (selector: string) =>
  act(async () => container.querySelector<HTMLButtonElement>(selector)!.click());

it.each([false, true])(
  'skips a reopened thread in Undo history even if the host row beats its receipt (row first: %s)',
  async (rowFirst) => {
    await start();
    await link(connected(1, ['placement_undo']));
    actReply = ({ id }) => ({ id, rev: 2 });
    await click('[aria-label="Retire other"]');
    await publishRows(2, thread('other', { rev: 2, placement: 'retired' }));
    await threadAction('move_backlog');
    await publishRows(3, thread('selected', { rev: 2, placement: 'backlog' }));
    let confirm!: () => void;
    actReply = ({ id }) => new Promise((resolve) => (confirm = () => resolve({ id, rev: 3 })));
    await threadAction('retire');
    if (!rowFirst) await act(async () => confirm());
    await publishRows(4, thread('selected', { rev: 3, placement: 'retired' }));
    expect(container.querySelector('[aria-label="Show moves"]')).not.toBeNull();
    expect(container.querySelector('.undo-foot .undo-caption span')!.textContent).toBe('selected');
    // Sending to a retired thread reopens it and invalidates both its moves.
    await publishRows(5, thread('selected', { rev: 4 }));
    if (rowFirst) {
      expect(container.querySelector('.undo-foot .undo-caption span')!.textContent).toBe(
        'selected',
      );
      await act(async () => confirm());
    }
    expect(container.querySelector('[aria-label="Retire selected"]')).not.toBeNull();
    expect(container.querySelector('.undo-foot .undo-caption span')!.textContent).toBe('other');
    expect(container.querySelector('[aria-label="Show moves"]')).toBeNull();
    actReply = ({ id }) => ({ id, rev: 3 });
    await act(async () =>
      document.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'z', ctrlKey: true, bubbles: true }),
      ),
    );
    expect(acts('undo_placement')).toBe(0);
    expect(acts('undo_placement', 'other')).toBe(1);
    expect(container.querySelector('.placement-undo')).toBeNull();
  },
);

it('keeps both moves across late rows, a move on another device and a refused Undo', async () => {
  await start();
  await link(connected(1, ['placement_undo']));
  const row = (rev: number, placement: Thread['placement']) =>
    publishRows(rev, thread('selected', { rev, placement }));
  const card = () => container.querySelector('.placement-undo');
  const undo = () => click('.undo-foot button');
  await row(2, 'active');
  actReply = () => ({ repeated: true });
  await threadAction('move_backlog');
  expect(card()).not.toBeNull();
  await row(3, 'backlog');
  actReply = ({ id }) => ({ id, rev: 5 });
  await threadAction('retire');
  await row(4, 'backlog'); // Not yet the revision in the receipt.
  expect(container.querySelector('[aria-label="Show moves"]')).not.toBeNull();
  await row(5, 'retired');
  await row(6, 'backlog'); // Another device moves it, then undoes that move.
  expect(card()).toBeNull();
  await row(7, 'retired');
  expect(container.querySelector('[aria-label="Show moves"]')).not.toBeNull();
  actReply = () => ({ placementRefused: true });
  await undo();
  actReply = ({ id }) => ({ id, rev: 8 });
  await undo();
  expect(card()).not.toBeNull(); // Still waiting for the first restore's row.
  await row(8, 'backlog');
  actReply = ({ id }) => ({ id, rev: 9 });
  await undo();
  expect(acts('undo_placement')).toBe(3);
  expect(card()).toBeNull();
});

it('removes a deleted thread from Undo when its tombstone overtakes the retirement row', async () => {
  const id = 'permanently-deleted';
  hosted.push(thread(id));
  await start();
  await link(connected(1, ['placement_undo']));
  actReply = () => ({ id, rev: 2 });
  await click(`[aria-label="Retire ${id}"]`);
  expect(container.querySelector('.placement-undo')).not.toBeNull();
  await publishRows(3, thread(id, { rev: 3, placement: 'retired', deleted: true }));
  expect(container.querySelector('.placement-undo')).toBeNull();
});

it.each([false, true])(
  'unwinds consecutive closes with Undo all unless the user navigated between them (navigated: %s)',
  async (navigated) => {
    const split = { left: 'selected', right: 'other', ratio: 0.4, focus: 'left' };
    localStorage.setItem('river-pilot-split', JSON.stringify(split));
    closable = ['selected', 'other'];
    hosted.push(thread('third'));
    await start();
    await link(connected(1, ['placement_undo']));
    actReply = ({ action, id }) => ({ id, rev: action === 'undo_placement' ? 3 : 2 });
    await threadAction('close_unused');
    await publishRows(2, thread('selected', { rev: 2, placement: 'retired' }));
    expect(selected()).toBe('other');
    if (navigated) {
      await click('[data-thread="third"] .thread-select');
      await click('[data-thread="other"] .thread-select');
    }
    await threadAction('close_unused');
    await publishRows(3, thread('other', { rev: 2, placement: 'retired' }));
    expect(selected()).toBe('');
    await click('[aria-label="Show moves"]');
    await click('.undo-all');
    expect(acts('undo_placement', 'other')).toBe(1);
    expect(acts('undo_placement', 'selected')).toBe(1);
    await publishRows(4, thread('other', { rev: 3 }));
    expect(selected()).toBe('other');
    await publishRows(5, thread('selected', { rev: 3 }));
    expect(selected()).toBe(navigated ? 'other' : 'selected');
    expect(pills()).toBe(navigated ? 0 : 2);
    if (!navigated) expect(JSON.parse(localStorage.getItem('river-pilot-split')!)).toEqual(split);
  },
);

it.each([false, true])(
  'restores a focused descendant and its split after retiring the parent (both panes move: %s)',
  async (both) => {
    const child = thread('child', { parent: 'parent' });
    const grandchild = thread('grandchild', { parent: child.id });
    const split = {
      left: both ? child.id : 'other',
      right: grandchild.id,
      ratio: 0.6,
      focus: 'right',
    };
    localStorage.setItem('river-pilot-selected', grandchild.id);
    localStorage.setItem('river-pilot-split', JSON.stringify(split));
    hosted.push(thread('parent'), child, grandchild);
    await start();
    await link(connected(1, ['placement_undo']));
    expect(pills()).toBe(2);
    actReply = ({ action }) => ({ id: 'parent', rev: action === 'undo_placement' ? 3 : 2 });
    await click('[aria-label="Retire parent"]');
    expect(selected()).toBe(both ? '' : 'other');
    await publishRows(
      2,
      thread('parent', { rev: 2, placement: 'retired' }),
      { ...child, rev: 2, placement: 'retired' },
      { ...grandchild, rev: 2, placement: 'retired' },
    );
    expect(pills()).toBe(0);
    expect(selected()).toBe(both ? '' : 'other');
    await click('.undo-foot button');
    expect(acts('undo_placement', 'parent')).toBe(1);
    await publishRows(3, thread('parent', { rev: 3 }), { ...child, rev: 3 });
    expect(pills()).toBe(0);
    await publishRows(4, { ...grandchild, rev: 3 });
    expect(selected()).toBe(grandchild.id);
    expect(JSON.parse(localStorage.getItem('river-pilot-split')!)).toEqual(split);
    expect(pills()).toBe(2);
  },
);

it.each([
  ['sidebar', 'bar'],
  ['sidebar', 'keyboard'],
  ['number shortcut', 'bar'],
  ['chief shortcut', 'bar'],
  ['chief icon', 'bar'],
])(
  'keeps the surviving thread when explicitly picked with the %s before Undo via %s',
  async (pick, source) => {
    const split = { left: 'selected', right: 'other', ratio: 0.4, focus: 'left' };
    localStorage.setItem('river-pilot-split', JSON.stringify(split));
    if (pick === 'number shortcut') {
      config = {
        ...config,
        keybindings: {
          chords: { select_thread: ['cmd+{n}'], go_to_tab: [] },
          bindings: { select_thread: ['mod+{n}'], go_to_tab: [] },
          errors: [],
        },
      };
    }
    await start();
    await link(connected(1, ['placement_undo']));
    actReply = ({ action, id }) => ({ id, rev: action === 'undo_placement' ? 3 : 2 });
    await threadAction('retire');
    await publishRows(
      2,
      thread('selected', { rev: 2, placement: 'retired' }),
      thread('other', { rev: 2, delegate: pick === 'chief shortcut' || pick === 'chief icon' }),
    );
    expect(selected()).toBe('other');
    const shortcut = (key: string, shiftKey = false) =>
      act(async () => {
        const event = new KeyboardEvent('keydown', {
          key,
          shiftKey,
          ctrlKey: true,
          bubbles: true,
          cancelable: true,
        });
        document.dispatchEvent(event);
        expect(event.defaultPrevented).toBe(true);
      });
    if (pick === 'sidebar') await click('[data-thread="other"] .thread-select');
    else if (pick === 'chief icon') await click('.chief-icon > button');
    else if (pick === 'number shortcut') await shortcut('1');
    else await shortcut('c', true);
    if (source === 'bar') await click('.undo-foot kbd');
    else await shortcut('z');
    expect(acts('undo_placement')).toBe(1);
    await publishRows(3, thread('selected', { rev: 3 }));
    expect(selected()).toBe('other');
    expect(pills()).toBe(0);
  },
);

it.each([false, true])(
  'waits for the restored row before restoring a split (navigated: %s)',
  async (navigated) => {
    const split = { left: 'selected', right: 'other', ratio: 0.4, focus: 'left' };
    localStorage.setItem('river-pilot-split', JSON.stringify(split));
    hosted.push(thread('third'));
    await start();
    await link(connected(1, ['placement_undo']));
    const row = (rev: number, placement: Thread['placement']) =>
      publishRows(rev, thread('selected', { rev, placement }));
    expect(pills()).toBe(2);
    actReply = ({ action }) =>
      action === 'undo_placement'
        ? thread('selected', { rev: 3 })
        : thread('selected', { rev: 2, placement: 'retired' });
    await threadAction('retire');
    await row(2, 'retired');
    expect(selected()).toBe('other');
    await click('.undo-foot button');
    expect(acts('undo_placement')).toBe(1);
    expect(pills()).toBe(0);
    expect(selected()).toBe('other');
    if (navigated) {
      // Even returning to the same thread is a new navigation generation.
      for (const id of ['third', 'other']) {
        await click(`[data-thread="${id}"] .thread-select`);
        expect(selected()).toBe(id);
      }
    }
    await row(3, 'active');
    expect(selected()).toBe(navigated ? 'other' : 'selected');
    expect(pills()).toBe(navigated ? 0 : 2);
    if (!navigated) expect(JSON.parse(localStorage.getItem('river-pilot-split')!)).toEqual(split);
  },
);

it.each([false, true])(
  'moves the row before the cleared draft reaches disk (save fails: %s)',
  async (fails) => {
    await start();
    await link(connected(1, ['placement_undo']));
    let finish!: () => void;
    const save = new Promise<boolean>((resolve, reject) => {
      finish = () => (fails ? reject(new Error('disk unavailable')) : resolve(true));
    });
    native.invoke.mockImplementation(async (command, args) =>
      command === 'compose_save_draft' ? save : respond(command, args),
    );
    const input = composer();
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
    for (const text of ['draft', '']) {
      await act(async () => {
        setter.call(input, text);
        input.dispatchEvent(new Event('input', { bubbles: true }));
      });
    }
    const retire = () => container.querySelector('button[aria-label="Retire selected"]');
    expect(retire()).not.toBeNull();
    actReply = () => thread('selected', { placement: 'retired', rev: 2 });
    await threadAction('retire');
    expect(native.invoke).toHaveBeenCalledWith('compose_save_draft', {
      draft: expect.objectContaining({ threadId: 'selected', text: '' }),
    });
    expect(acts('place_with_undo')).toBe(0);
    expect(retire()).toBeNull();
    expect(container.querySelector('.placement-undo')).not.toBeNull();
    expect(localStorage.getItem('river-pilot-pending-intents:hub')).toBeNull();
    if (fails) {
      await act(async () =>
        container.querySelector<HTMLButtonElement>('.undo-foot button')!.click(),
      );
    }
    await act(async () => finish());
    native.invoke.mockImplementation(async (command, args) => respond(command, args));
    if (fails) await flushDrafts('selected');
    expect(acts('place_with_undo')).toBe(fails ? 0 : 1);
    expect(acts('undo_placement')).toBe(0);
    expect(!!retire()).toBe(fails);
    expect(container.textContent).not.toContain('disk unavailable');
  },
);

it.each([true, false])(
  'ignores a stale Close on a retired thread but still closes it from Backlog (Undo: %s)',
  async (undo) => {
    closable = ['selected'];
    await start();
    await link(connected(1, undo ? ['placement_undo'] : []));
    // The owner still lists the empty thread as closable after it retires.
    await publishRows(2, thread('selected', { rev: 2, placement: 'retired' }));
    await threadAction('close_unused');
    expect(acts('place_with_undo')).toBe(0);
    expect(acts('close_thread')).toBe(0);
    expect(selected()).toBe('selected');

    await publishRows(3, thread('selected', { rev: 3, placement: 'backlog' }));
    actReply = () => thread('selected', { rev: 4, placement: 'retired' });
    await threadAction('close_unused');
    expect(acts('place_with_undo')).toBe(undo ? 1 : 0);
    expect(acts('close_thread')).toBe(undo ? 0 : 1);
  },
);

it('resends the same reversible close and Undo commands on link return, recovering the selection only if untouched', async () => {
  closable = ['selected'];
  await start();
  const capabilities = ['placement_undo'];
  await link(connected(1, capabilities));
  const attempts = new Map<string, number>();
  actReply = ({ action }) => {
    if (action !== 'place_with_undo' && action !== 'undo_placement') return {};
    attempts.set(action, (attempts.get(action) ?? 0) + 1);
    if (attempts.get(action) === 1) throw `${LINK_PREFIX}unreachable`;
    return { id: 'selected', rev: action === 'place_with_undo' ? 2 : 3, repeated: true };
  };
  await threadAction('close_unused');
  expect(acts('close_thread')).toBe(0);
  expect(acts('place_with_undo')).toBe(1);
  expect(localStorage.getItem('river-pilot-selected')).toBe('');
  expect(document.activeElement?.tagName).not.toBe('TEXTAREA');
  const undo = new KeyboardEvent('keydown', {
    ctrlKey: true,
    key: 'z',
    bubbles: true,
    cancelable: true,
  });
  await act(async () => document.dispatchEvent(undo));
  expect(undo.defaultPrevented).toBe(true);
  expect(acts('undo_placement')).toBe(0);
  await bounce(2, capabilities);
  expect(acts('place_with_undo')).toBe(2);
  expect(acts('undo_placement')).toBe(1);
  await bounce(3, capabilities);
  expect(acts('undo_placement')).toBe(2);
  // Neither repeated receipt includes a thread row. Wait for the owner's
  // restored row rather than selecting the optimistic retirement.
  expect(localStorage.getItem('river-pilot-selected')).toBe('');
  await act(async () => {
    native.listeners.get('river-pilot-rows')!({
      payload: { entries: [rowEntry(thread('selected', { rev: 3 }), 3)], through: 3 },
    });
    await nextFrame();
  });
  expect(localStorage.getItem('river-pilot-selected')).toBe('selected');
  expect(document.activeElement?.tagName).not.toBe('TEXTAREA');
  const commands = native.invoke.mock.calls
    .filter(([name, args]) => name === 'act' && args?.command)
    .map(([, args]) => args);
  expect(commands).toHaveLength(4);
  expect(commands[0]).toEqual(commands[1]);
  expect(commands[2]).toEqual(commands[3]);
  expect(commands[0]?.command).not.toEqual(commands[2]?.command);
});

it.each(['place_with_undo', 'undo_placement'])(
  'discards expired %s after a restart without sending it or blocking the next edit',
  async (action) => {
    const at = Date.now() - 25 * 60 * 60 * 1000;
    const key = 'river-pilot-pending-intents:hub';
    localStorage.setItem(
      key,
      JSON.stringify([
        {
          id: 'lost',
          threadId: 'selected',
          action: { action, id: 'selected', token: 'old', from: 'active', placement: 'retired' },
          at,
          sentAt: at,
          command: true,
        },
        {
          id: 'later',
          threadId: 'selected',
          action: { action: 'set_title', id: 'selected', title: 'Later' },
          at: Date.now(),
        },
      ]),
    );
    await start();
    await link(connected(1, ['placement_undo']));
    await bounce(2, ['placement_undo']);
    expect(acts(action)).toBe(0);
    expect(acts('set_placement')).toBe(0);
    expect(acts('set_title')).toBe(1);
    expect(localStorage.getItem(key)).toBeNull();
    expect(container.querySelector('[data-thread="selected"]')).not.toBeNull();
  },
);

it.each(['place_with_undo', 'undo_placement'])(
  'releases a parked %s and a waiting Undo at the receipt deadline without claiming refusal',
  async (lost) => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] });
    closable = ['selected'];
    await start();
    await link(connected(1, ['placement_undo']));
    actReply = ({ action }) => {
      if (action === lost) throw new Error('Lost reply');
      return thread('selected', { placement: 'retired' });
    };
    await threadAction('close_unused');
    await act(async () => container.querySelector<HTMLButtonElement>('.undo-foot button')!.click());
    const key = 'river-pilot-pending-intents:hub';
    expect(localStorage.getItem(key)).not.toBeNull();
    vi.setSystemTime(Date.now() + 25 * 60 * 60 * 1000);
    if (lost === 'place_with_undo') await bounce(2, ['placement_undo']);
    else await act(async () => vi.advanceTimersByTimeAsync(1_000));
    expect(acts(lost)).toBe(1);
    expect(acts('undo_placement')).toBe(lost === 'undo_placement' ? 1 : 0);
    expect(localStorage.getItem(key)).toBeNull();
    expect(container.querySelector('.placement-undo')).toBeNull();
    expect(container.querySelector('[data-thread="selected"]')).not.toBeNull();
    expect(localStorage.getItem('river-pilot-selected')).toBe('');
  },
);

it('rolls back only a confirmed failed forward receipt and does not run a waiting Undo', async () => {
  closable = ['selected'];
  await start();
  const capabilities = ['placement_undo'];
  await link(connected(1, capabilities));
  actReply = ({ action }) => {
    if (action === 'place_with_undo') throw new Error('Failed to forward');
    return {};
  };
  await threadAction('close_unused');
  await act(async () => container.querySelector<HTMLButtonElement>('.undo-foot button')!.click());
  expect(acts('place_with_undo')).toBe(1);
  expect(acts('undo_placement')).toBe(0);
  expect(container.textContent).not.toContain('Failed to forward');
  actReply = () => ({ placementRefused: true });
  await bounce(2, capabilities);
  await bounce(3, capabilities);
  expect(acts('place_with_undo')).toBe(2);
  expect(acts('undo_placement')).toBe(0);
  expect(container.querySelector('.undo-foot')).toBeNull();
  expect(localStorage.getItem('river-pilot-selected')).toBe('selected');
  expect(container.querySelector('[data-thread="selected"]')).not.toBeNull();
});

it('replays an uncertain inverse with the same command but retries a refused one with a fresh command', async () => {
  closable = ['selected'];
  await start();
  const capabilities = ['placement_undo'];
  await link(connected(1, capabilities));
  const replies = [{}, { placementRefused: true }, { repeated: true }];
  actReply = ({ action }) =>
    action === 'undo_placement' ? replies.shift() : thread('selected', { placement: 'retired' });
  await threadAction('close_unused');
  const undo = () =>
    act(async () => container.querySelector<HTMLButtonElement>('.undo-foot button')!.click());
  await undo();
  expect(acts('undo_placement')).toBe(1);
  expect(localStorage.getItem('river-pilot-selected')).toBe('');
  await bounce(2, capabilities);
  expect(localStorage.getItem('river-pilot-selected')).toBe('');
  await undo();
  expect(localStorage.getItem('river-pilot-selected')).toBe('selected');
  const attempts = native.invoke.mock.calls
    .filter(
      ([name, args]) =>
        name === 'act' && (args?.action as { action: string }).action === 'undo_placement',
    )
    .map(([, args]) => args!);
  expect(attempts).toHaveLength(3);
  expect(attempts[0]).toEqual(attempts[1]);
  expect(attempts[2].action).toEqual(attempts[1].action);
  expect(attempts[2].command).not.toEqual(attempts[1].command);
});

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
  await act(async () => {
    native.listeners.get('river-pilot-rows')!({
      payload: { entries: [rowEntry(thread('selected', { position: 1, rev: 2 }), 2)], through: 2 },
    });
    await nextFrame();
  });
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
  await act(async () => {
    native.listeners.get('river-pilot-rows')!({
      payload: { entries: [rowEntry(thread('selected', { position: 1, rev: 2 }), 2)], through: 2 },
    });
    await nextFrame();
  });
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
  const dismiss = card(storage)[0].querySelector<HTMLButtonElement>(
    `button[aria-label="Dismiss: ${storage}"]`,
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
  await act(async () => {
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
    });
    await nextFrame();
  });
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

it.each([
  ['visible', 1],
  ['filtered', 1],
  ['moved', 0],
  ['shared partner', 2],
  ['create warp', null],
  ['peer reassigned before snapshot', null],
  ['peer reassigned during snapshot', null],
  ['peer reassigned in snapshot', null],
  ['partner reordered in snapshot', null],
  ['partner reordered in stream', null],
  ['prior partner move answered', 1],
  ['prior partner move pending', 1],
  ['prior partner move answered together', 1],
  ['newer rows', 2],
  ['rows pending', 2],
  ['reconnect', 1],
  ['reconnect to older hub', null],
  ['older hub, rows pending', 1],
  ['older hub, rows received', 1],
  ['older hub, another split', 2],
  ['rollback and upgrade', null],
  ['peer event pending', 1],
  ['older hub, peer event pending', 1],
  ['activation pending', 1],
  ['created before rows', 1],
  ['close answered', 0],
  ['close pending', 1],
  ['refused', null],
  ['another split', 2],
] as const)(
  'positions the partner when dragging a pill out of a split (%s)',
  async (scenario, position) => {
    vi.useFakeTimers();
    hostedWarps.push({ id: 'elsewhere', name: 'Elsewhere', color: 0 });
    const olderHub = scenario.startsWith('older hub');
    const peer = scenario.endsWith('peer event pending');
    const peerPartner = scenario.startsWith('peer reassigned');
    const reordered = scenario.startsWith('partner reordered');
    const prior = scenario.startsWith('prior partner move');
    const between = peer ? 'z-peer' : 'between';
    const hubRev = olderHub ? undefined : 1;
    const activating = scenario === 'activation pending';
    const closing = scenario === 'close answered' || scenario === 'close pending';
    if (closing) closable = ['other'];
    let partner = 'partner';
    if (!peer) hosted.push(thread(between, { position: 2 }));
    const original = thread(partner, {
      position: prior ? 1 : 3,
      placement: activating ? 'backlog' : 'active',
      ...(peerPartner && { host: 'peer' }),
    });
    if (!peerPartner && scenario !== 'created before rows') hosted.push(original);
    let confirm!: (rows: Thread[]) => void;
    let refuse!: (error: Error) => void;
    const drop = new Promise<Thread[]>((resolve, reject) => {
      confirm = resolve;
      refuse = reject;
    });
    const moves: unknown[] = [];
    let finishClose: (() => void) | undefined;
    let confirmSecond!: (rows: Thread[]) => void;
    actReply = (action) => {
      if (action.action === 'close_thread' && scenario === 'close pending')
        return new Promise<void>((resolve) => (finishClose = resolve));
      if (action.action === 'set_placement') return { id: action.id, rev: 2 };
      if (action.action !== 'move_thread') return {};
      moves.push(action);
      if (action.id === between)
        return new Promise<Thread[]>((resolve) => (confirmSecond = resolve));
      return action.id === 'selected' ? drop : [];
    };
    await start();
    await link(connected(1, olderHub ? [] : ['hub_rev']));
    const publishPeer = (row: Thread) =>
      act(async () => {
        native.listeners.get('river-pilot-event')!({
          payload: { kind: 'thread', threadId: row.id, thread: row },
        });
        vi.advanceTimersToNextFrame();
      });
    if (peer) await publishPeer(thread(between, { host: 'peer', position: 2 }));
    if (peerPartner) await publishPeer(original);
    let publishCreation: (() => void) | undefined;
    if (scenario === 'created before rows') {
      const rows = new Promise<void>((resolve) => (publishCreation = resolve));
      native.invoke.mockImplementation(async (command, args) => {
        if (command === 'rows') await rows;
        return respond(command, args);
      });
      await click('.new-thread');
      partner = hosted.at(-1)!.id;
      expect(partner).not.toBe('between');
    }
    if (activating) {
      const backlog = [...container.querySelectorAll('button')].find((b) =>
        b.textContent?.includes('Backlog'),
      )!;
      await act(async () => backlog.click());
      await click('[aria-label="Activate partner"]');
      expect(acts('set_placement', 'partner')).toBe(1);
    }
    const drag = async (selector: string) => {
      const row = container.querySelector<HTMLElement>(selector)!;
      await act(async () =>
        row.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 })),
      );
    };
    const earlier = { ...original, position: 3, hubRev: 1, rev: 1 };
    let finishEarlier!: () => void;
    if (prior) {
      const reply = actReply;
      actReply = () => new Promise((resolve) => (finishEarlier = () => resolve([earlier])));
      await drag('.thread-row[data-thread="partner"]');
      await act(async () => native.drag!.drop({ after: between, ahead: null, warp: null }));
      expect(acts('move_thread', partner)).toBe(1);
      actReply = reply;
      if (scenario === 'prior partner move answered') await act(async () => finishEarlier());
    }
    await drag(`.thread-row[data-thread="${partner}"]`);
    await act(async () => native.drag!.split('selected'));
    await drag('.split-pill[data-pill-thread="selected"]');
    await act(async () => native.drag!.prepare!());
    if (scenario === 'another split') {
      await act(async () => native.drag!.split('between'));
      expect(moves).toEqual([{ action: 'move_thread', id: 'partner', position, warp: null }]);
      return;
    }
    const shifted = thread(between, { position: 1, ...(peer && { host: 'peer' }) });
    // Dropped after `between` and ahead of the partner, whose earlier move
    // already shows below `between`, so the pill lands between the two.
    const dragged = thread('selected', { position: 2, hubRev, rev: 2 });
    if (olderHub) {
      // Before hub_rev the window used the visible order at 100 ms, without
      // waiting for an answer or asking the hub for another snapshot.
      native.invoke.mockClear();
      if (scenario === 'older hub, another split')
        await act(async () => native.drag!.split(between));
      else await act(async () => native.drag!.drop({ after: between, ahead: partner, warp: null }));
      const startedAt = Date.now();
      if (scenario === 'older hub, rows received') await publishRows(2, shifted, dragged);
      if (peer) await publishRows(2, dragged);
      const remaining = Math.max(1, 100 - (Date.now() - startedAt));
      await act(async () => vi.advanceTimersByTimeAsync(remaining - 1));
      expect(acts('move_thread', partner)).toBe(0);
      expect(loadDeferred(localStorage, 'hub').some((edit) => edit.follow)).toBe(false);
      await act(async () => vi.advanceTimersByTimeAsync(1));
      expect(moves.at(-1)).toEqual({ action: 'move_thread', id: partner, position, warp: null });
      await act(async () => confirm([shifted, dragged]));
      expect(acts('move_thread', partner)).toBe(1);
      expect(native.invoke.mock.calls.some(([cmd]) => cmd === 'snapshot')).toBe(false);
      return;
    }
    await act(async () => native.drag!.drop({ after: between, ahead: partner, warp: null }));
    await act(async () => vi.advanceTimersByTimeAsync(500));
    expect(moves).toEqual([
      { action: 'move_thread', id: 'selected', position: dragged.position, warp: null },
    ]);
    if (scenario === 'refused') {
      await act(async () => refuse(new Error('Move refused')));
      expect(moves).toHaveLength(1);
      return;
    }
    let latest = [thread('other'), shifted, dragged, { ...original, id: partner }];
    const reassigned = { ...original, warp: 'elsewhere', rev: 2 };
    if (scenario === 'peer reassigned before snapshot') await publishPeer(reassigned);
    if (peerPartner && scenario !== 'peer reassigned during snapshot') latest[3] = reassigned;
    if (prior) latest = [thread('other'), shifted, dragged, earlier];
    if (reordered) {
      // A different window dragged the partner to the top, without changing its warp.
      const order = [
        { ...original, position: 0, hubRev: 1, rev: 1 },
        thread('other', { position: 1 }),
        { ...shifted, position: 2 },
        { ...dragged, position: 3 },
      ];
      if (scenario === 'partner reordered in snapshot') latest = order;
      else await publishRows(2, ...order);
    }
    if (peer) {
      // Local rows can confirm the drop before the shifted peer's event arrives.
      await publishRows(2, dragged);
    } else if (closing) {
      await click('[aria-label="Close other"]');
      await settle();
      expect(acts('close_thread', 'other')).toBe(1);
    } else if (scenario === 'newer rows' || scenario === 'rows pending') {
      // The hub already shows a later move of 'between' to last. The owner still lags.
      latest = [
        thread('other'),
        thread('selected', { position: 1, hubRev, rev: 1, host: 'peer' }),
        thread('partner', { position: 2 }),
        thread('between', { position: 3, hubRev }),
      ];
      if (scenario === 'newer rows') await publishRows(2, ...latest);
    } else if (scenario === 'filtered') {
      await act(async () =>
        container.querySelector<HTMLButtonElement>('[data-warp-link]')!.click(),
      );
      expect(container.querySelector('[data-warp-filter="elsewhere"]')).not.toBeNull();
      expect(container.querySelector('.thread-row[data-thread="partner"]')).toBeNull();
    } else if (scenario === 'create warp') {
      HTMLDialogElement.prototype.showModal = function () {};
      HTMLDialogElement.prototype.close = function () {};
      await click('.thread-row[data-thread="partner"] .thread-select');
      await threadAction('create_warp');
      const input = container.querySelector<HTMLInputElement>('.warp-dialog input[required]')!;
      await act(async () => {
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
        setter.call(input, 'Work');
        input.dispatchEvent(new Event('input', { bubbles: true }));
      });
      await click('.warp-dialog button[type="submit"]');
      expect(native.invoke).toHaveBeenCalledWith('act', {
        action: expect.objectContaining({ action: 'create_warp', threads: [partner] }),
      });
      latest.at(-1)!.warp = 'work';
    } else if (scenario === 'shared partner') {
      await publishRows(2, ...latest);
      await drag('.thread-row[data-thread="partner"]');
      await act(async () => native.drag!.split(between));
      await drag('.split-pill[data-pill-thread="between"]');
      await act(async () => native.drag!.prepare!());
      await act(async () => native.drag!.drop({ after: null, ahead: 'other', warp: null }));
      expect(acts('move_thread', between)).toBe(1);
    } else if (scenario === 'moved') {
      await drag('.thread-row[data-thread="partner"]');
      await act(async () => native.drag!.drop({ after: null, ahead: 'other', warp: null }));
    }
    let disconnected = scenario.startsWith('reconnect') || scenario === 'rollback and upgrade';
    native.invoke.mockImplementation(async (command, args) => {
      if (command !== 'rows' && command !== 'snapshot') return respond(command, args);
      if (disconnected) throw `${LINK_PREFIX}the link dropped`;
      if (command === 'snapshot') {
        if (scenario === 'peer reassigned during snapshot')
          native.listeners.get('river-pilot-event')!({
            payload: { kind: 'thread', threadId: partner, thread: reassigned },
          });
        return { ...(respond(command) as object), threads: latest };
      }
      return {
        entries: latest.filter((t) => t.host !== 'peer').map((t) => rowEntry(t, 2)),
        through: 2,
      };
    });
    await act(async () => {
      confirm([shifted, dragged]);
      if (scenario === 'prior partner move answered together') finishEarlier();
    });
    if (scenario === 'prior partner move pending') {
      // Waiting for an earlier partner move must not block later edits to the dragged thread.
      await click('.thread-row[data-thread="selected"] .thread-select');
      await threadAction('unread');
      expect(acts('set_unread', 'selected')).toBe(1);
      await act(async () => finishEarlier());
      await publishRows(2, earlier);
    }
    if (scenario === 'shared partner') {
      expect(acts('move_thread', partner)).toBe(0);
      latest = [thread(between), thread('other', { position: 1 }), dragged, original];
      await act(async () => confirmSecond(latest));
      expect(moves.slice(2)).toEqual([
        { action: 'move_thread', id: partner, position, warp: null },
      ]);
      return;
    }
    if (scenario === 'create warp' || peerPartner || reordered) {
      expect(moves).toHaveLength(1);
      return;
    }
    if (disconnected) {
      expect(moves).toHaveLength(1);
      // A rolled-back desktop replays every action in the original queue.
      expect(localStorage.getItem('river-pilot-pending-intents:hub')).toBeNull();
      if (scenario === 'rollback and upgrade') {
        // The old client moves the partner to another warp. Reopening the
        // new version keeps local storage, but starts a new window session.
        await act(async () => root.unmount());
        sessionStorage.clear();
        hosted.find((t) => t.id === partner)!.warp = 'elsewhere';
        root = createRoot(container);
        await start();
        await link(connected(1));
        await settle();
        expect(moves).toHaveLength(1);
        expect(loadDeferred(localStorage, 'hub')).toEqual([]);
        return;
      }
      expect(loadDeferred(localStorage, 'hub')).toEqual([]);
      expect(loadDeferred(sessionStorage, 'hub')).toMatchObject([
        { moveConfirmed: true, follow: { id: partner } },
      ]);
      disconnected = false;
      const rollback = scenario === 'reconnect to older hub';
      await bounce(1, rollback ? [] : ['hub_rev']);
      await settle();
      if (rollback) {
        expect(moves).toHaveLength(1);
        expect(loadDeferred(sessionStorage, 'hub')).toEqual([]);
        return;
      }
    }
    if (peer) await publishPeer(shifted);
    expect(moves.slice(1)).toEqual([{ action: 'move_thread', id: partner, position, warp: null }]);
    if (scenario === 'reconnect') {
      expect(loadDeferred(localStorage, 'hub')).toEqual([]);
      expect(loadDeferred(sessionStorage, 'hub')).toEqual([]);
    }
    await act(async () => {
      finishClose?.();
      publishCreation?.();
    });
  },
);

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
