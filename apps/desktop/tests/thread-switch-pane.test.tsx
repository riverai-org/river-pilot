// @vitest-environment jsdom
/**
 * Each thread remembers whether its workspace pane beside the chat is open or closed:
 * visiting a thread with no open pane and returning restores the open pane, while explicitly
 * closing a thread's pane keeps it closed across switches and off-screen agent document
 * updates. Switching threads never opens a closed thread list, and explicit opens (file link,
 * plan/brief chip, on-screen `ui open_document`, path request, toggle) open the pane and save
 * that thread's choice. Fullscreen tabs (`takeover`) remain unaffected.
 *
 * The real window and workspace pane, on a fake host, in a window wide enough for the pane's
 * column.
 */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { act as appAction } from '../src/api';
import type { FilePreview } from '../src/fileBuffer';
import { runAction } from '../src/keys';
import { NAVIGATION_KEY, type NavigationState } from '../src/navigation';
import { defaultConfig, type Item, type PlanSummary, type Thread } from '../src/types';
import { OPEN_WORKSPACE_DOCUMENT, type WorkspaceDocumentRequest } from '../src/workspace';

const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
  listeners: new Map<string, Set<(event: { payload: unknown }) => void>>(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: native.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, callback: (event: { payload: unknown }) => void) => {
    const listening = native.listeners.get(name) ?? new Set();
    native.listeners.set(name, listening.add(callback));
    return () => listening.delete(callback);
  }),
  emit: vi.fn(async () => {}),
}));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({}) }));
vi.mock('@tauri-apps/api/webview', () => ({
  getCurrentWebview: () => ({ setZoom: vi.fn(async () => {}) }),
}));
vi.mock('@tauri-apps/plugin-opener', () => ({ revealItemInDir: vi.fn(), openUrl: vi.fn() }));
vi.mock('../src/windowWatch', () => ({ watchWindowFit: () => () => {} }));
vi.mock('../src/fullScreenPreference', () => ({ applyFullScreenPreference: async () => {} }));

const PLAN = '655030ad-1111-4222-8333-444455556666';
const BRIEF = 'b71ef000-0000-4000-8000-000000000004';
const summary = (id: string, threadId: string, kind: PlanSummary['kind']): PlanSummary => ({
  id,
  threadId,
  kind,
  title: kind === 'brief' ? 'Research state' : 'Rollout plan',
  summary: '',
  revision: 1,
  at: '2026-11-20T12:00:00Z',
});
const PLANS = [summary(PLAN, 'other', 'plan'), summary(BRIEF, 'home', 'brief')];

vi.mock('../src/api', () => ({
  act: vi.fn(),
  saveThread: vi.fn(async () => ({})),
  workflow: vi.fn(async (_thread: string, operation: string) => {
    if (operation === 'plans') return { plans: PLANS };
    if (operation === 'prs') return { prs: [] };
    // Anything else: the host has not answered.
    return new Promise(() => {});
  }),
  backend: vi.fn(async (method: string) =>
    method === 'daily_moments' ? [] : { docs: [], skills: [], invalidSkills: [] },
  ),
}));
// What each document shows has its own tests; these are about whether the pane shows.
vi.mock('../src/ThreadHeader', () => ({
  ThreadHeader: () => null,
  useDetails: () => ({ details: undefined, error: '' }),
  prefetchDetails: async () => {},
}));
vi.mock('../src/Activity', () => ({ Activity: () => null }));
vi.mock('../src/StatusBoard', () => ({ StatusBoard: () => null }));
vi.mock('../src/PullRequestsPage', () => ({ PullRequestsPage: () => null }));
vi.mock('../src/PlanPane', () => ({ PlanPane: () => null }));
vi.mock('../src/PlanList', async (original) => ({
  ...(await original<typeof import('../src/PlanList')>()),
  PlanList: () => null,
}));
vi.mock('../src/BriefList', () => ({ BriefList: () => null }));
vi.mock('../src/ThreadChanges', () => ({ ThreadChanges: () => null }));
vi.mock('../src/ThreadInstructions', () => ({
  Scratchpad: () => null,
  ThreadInstructions: () => null,
}));
vi.mock('../src/FileEditor', () => ({ default: () => null }));
vi.mock('../src/OrphanDrafts', () => ({ OrphanDrafts: () => null }));
vi.mock('../src/NeedsYou', async (original) => ({
  ...(await original<typeof import('../src/NeedsYou')>()),
  NeedsYou: () => null,
}));
vi.mock('../src/StatusBar', () => ({ StatusBar: () => null }));
vi.mock('../src/Toast', async (original) => ({
  ...(await original<typeof import('../src/Toast')>()),
  Toast: () => null,
}));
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

function thread(id: string, overrides: Partial<Thread> = {}): Thread {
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
    ...overrides,
  };
}

/** The Chief of Staff's dashboard: the document its agent opened while it was off screen. */
const DASHBOARD = '/tmp/project/cos-dashboard.html';
const dashboardTab = `file:${DASHBOARD}`;

/** A message in the home thread with a link of each kind. */
const message: Item = {
  id: 'links',
  seq: 1,
  threadId: 'home',
  kind: 'assistant',
  state: 'complete',
  text: [
    'Ask [Other](thread:other) or [Closed](thread:closed).',
    `Read [the plan](plan:${PLAN}) and [the brief](brief:${BRIEF}).`,
    'See [README](README.md).',
  ].join('\n\n'),
};

let container: HTMLDivElement;
let root: Root;
let storage: Map<string, string>;
const innerWidth = window.innerWidth;

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}
/** The dashboard's read, which the test answers once the Chief of Staff's pane asks. */
let dashboard = deferred<FilePreview>();

/**
 * The window on the home thread, its workspace pane `right` and its thread list `left`, the
 * pane `beside` the chat or in its place (`takeover`). `other` left its own pane open with a
 * tab in front; `empty` has no open file or saved pane choice; `closed` explicitly hid its
 * pane despite having a tab; the Chief of Staff's agent opened `chief` while it was off screen.
 */
async function start({
  left,
  right,
  chief = DASHBOARD,
  chiefPane,
  placement = 'beside',
  perThread = true,
}: {
  left: 'shown' | 'hidden';
  right: 'shown' | 'hidden';
  chief?: string;
  chiefPane?: 'shown' | 'hidden';
  placement?: 'beside' | 'takeover';
  /** Whether each thread keeps its own pane choice (Settings → Appearance); off, one for all. */
  perThread?: boolean;
}) {
  storage = new Map([
    ['river-pilot-selected', 'home'],
    ['river-pilot-pane-per-thread', perThread ? 'thread' : 'all'],
    ['river-pilot-pane-start', placement],
    ['river-pilot-pane-left', left],
    ['river-pilot-pane-right-home', right],
    ['river-pilot-pane-right-other', 'shown'],
    [
      'river-pilot-workspace-other',
      JSON.stringify({ tabs: [{ id: 'plans', kind: 'plans' }], active: 'plans' }),
    ],
    ['river-pilot-pane-right-closed', 'hidden'],
    [
      'river-pilot-workspace-closed',
      JSON.stringify({ tabs: [{ id: 'plans', kind: 'plans' }], active: 'plans' }),
    ],
    ...(chiefPane ? ([['river-pilot-pane-right-chief', chiefPane]] as const) : []),
  ]);
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
    clear: () => storage.clear(),
    key: (at: number) => [...storage.keys()][at] ?? null,
    get length() {
      return storage.size;
    },
  });
  const threads = [
    thread('home'),
    thread('other', { position: 1 }),
    thread('empty', { position: 2 }),
    thread('closed', { position: 3 }),
    thread('chief', { position: 4, delegate: true, title: 'Chief of Staff', document: chief }),
  ];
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
        needsHuman: [],
      };
    if (command === 'transcript_page')
      return {
        threadId: args?.threadId,
        items: args?.threadId === 'home' ? [message] : [],
        before: null,
      };
    if (command === 'attach_host') return '';
    // The app keeps no off of usage analytics that waits for its daemon.
    if (command === 'usage_state') return { epoch: 1, reporting: false, pending: false, host: '' };
    if (command === 'classify_path')
      return { kind: 'file', path: `/tmp/project/${String(args?.path)}` };
    if (command === 'preview_document')
      return args?.path === DASHBOARD
        ? dashboard.promise
        : { kind: 'binary', path: `/tmp/project/${String(args?.path)}` };
    // Anything else the window asks for: nothing to show.
    return undefined;
  });
  await act(async () => root.render(<App />));
  await vi.waitFor(() =>
    expect(
      container.querySelector('[data-link-kind="thread"][data-link-id="other"]'),
    ).not.toBeNull(),
  );
  expect(panes()).toEqual({ left, right });
}

const app = () => container.querySelector<HTMLElement>('.app')!;
const panes = () => ({ left: app().dataset.left, right: app().dataset.right });
const selected = () => storage.get('river-pilot-selected');
const place = () =>
  (JSON.parse(sessionStorage.getItem(NAVIGATION_KEY)!) as NavigationState).current.location;
/** The tab in front in the workspace pane, shown or not. */
const front = () =>
  container.querySelector('.document-pane [role="tab"][aria-selected="true"]')?.id ?? null;

async function click(selector: string) {
  const target = container.querySelector<HTMLElement>(selector);
  expect(target, selector).not.toBeNull();
  await act(async () => target!.click());
}

/** Goes to the other thread by the link in home's chat, once its tab is up in its pane. */
async function followLink() {
  await click('[data-link-kind="thread"][data-link-id="other"]');
  await vi.waitFor(() => expect([selected(), front()]).toEqual(['other', 'tab-plans']));
}

/** Goes to the Chief of Staff by its shortcut, once `tab`, its agent's document, is in front. */
async function pressChief(tab = dashboardTab) {
  await act(async () => void runAction('open_chief'));
  await vi.waitFor(() => expect(selected()).toBe('chief'));
  if (tab === dashboardTab) {
    // Its pane reads the dashboard as it opens; the read comes back.
    await vi.waitFor(() =>
      expect(native.invoke).toHaveBeenCalledWith(
        'preview_document',
        expect.objectContaining({ path: DASHBOARD }),
      ),
    );
    await act(async () => dashboard.resolve({ kind: 'binary', path: DASHBOARD }));
  }
  await vi.waitFor(() => expect(front()).toBe(`tab-${tab}`));
  expect(place().document?.id).toBe(tab);
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  sessionStorage.clear();
  dashboard = deferred<FilePreview>();
  window.innerWidth = 1440;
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
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  Element.prototype.scrollIntoView = () => {};
  vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  window.innerWidth = innerWidth;
  native.listeners.clear();
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

async function navigateBack() {
  // Back goes through the window's history: the move is made once it pops.
  await act(async () => {
    const popped = new Promise((done) => window.addEventListener('popstate', done, { once: true }));
    runAction('navigate_back');
    await popped;
  });
}

describe('per-thread right workspace pane state across thread switches', () => {
  it('restores a thread’s open file panel after visiting a thread with no file open', async () => {
    await start({ left: 'shown', right: 'hidden' });
    await click('.message-content a[href="README.md"], a.file-reference[href="README.md"]');
    await vi.waitFor(() =>
      expect([panes().right, front()]).toEqual(['shown', 'tab-file:/tmp/project/README.md']),
    );
    expect(storage.get('river-pilot-pane-right-home')).toBe('shown');

    // Visit a thread with no open file: only chat is shown there.
    await click('[data-thread="empty"] .thread-select');
    await vi.waitFor(() => expect(selected()).toBe('empty'));
    expect(panes().right).toBe('hidden');

    // Return to the first thread: its right panel reopens with its file in front.
    await click('[data-thread="home"] .thread-select');
    await vi.waitFor(() =>
      expect([selected(), panes().right, front()]).toEqual([
        'home',
        'shown',
        'tab-file:/tmp/project/README.md',
      ]),
    );
    expect(storage.get('river-pilot-pane-right-home')).toBe('shown');

    // Visiting empty and returning via browser Back also restores the open panel.
    await click('[data-thread="empty"] .thread-select');
    await vi.waitFor(() => expect(selected()).toBe('empty'));
    expect(panes().right).toBe('hidden');
    await navigateBack();
    await vi.waitFor(() => expect([selected(), panes().right]).toEqual(['home', 'shown']));
  });

  it('keeps an explicitly closed thread panel closed after visiting another thread and returning', async () => {
    await start({ left: 'shown', right: 'hidden' });
    await click('.message-content a[href="README.md"], a.file-reference[href="README.md"]');
    await vi.waitFor(() => expect(panes().right).toBe('shown'));
    await click('button[aria-label="Hide right pane"]');
    expect(panes().right).toBe('hidden');
    expect(storage.get('river-pilot-pane-right-home')).toBe('hidden');

    // Visit a thread whose own panel is open, then return to home: home stays closed.
    await click('[data-thread="other"] .thread-select');
    await vi.waitFor(() => expect([selected(), front()]).toEqual(['other', 'tab-plans']));
    expect(panes().right).toBe('shown');

    await click('[data-thread="home"] .thread-select');
    await vi.waitFor(() => expect(selected()).toBe('home'));
    expect(panes().right).toBe('hidden');
    expect(storage.get('river-pilot-pane-right-home')).toBe('hidden');
  });

  it('keeps a closed target thread’s pane closed via link, sidebar row, and history', async () => {
    await start({ left: 'shown', right: 'shown' });
    // Link to a thread whose own pane is closed: stays closed.
    await click('[data-link-kind="thread"][data-link-id="closed"]');
    await vi.waitFor(() => expect([selected(), front()]).toEqual(['closed', 'tab-plans']));
    expect(panes()).toEqual({ left: 'shown', right: 'hidden' });
    expect(place().document?.id).toBe('plans');

    // Returning to home restores home's open pane; switching to closed by row keeps closed hidden.
    await click('[data-thread="home"] .thread-select');
    await vi.waitFor(() => expect([selected(), panes().right]).toEqual(['home', 'shown']));
    await click('[data-thread="closed"] .thread-select');
    await vi.waitFor(() => expect([selected(), panes().right]).toEqual(['closed', 'hidden']));

    // Back to home reopens home, and visiting closed again via sidebar/Back keeps closed hidden.
    await click('[data-thread="home"] .thread-select');
    await vi.waitFor(() => expect(selected()).toBe('home'));
    await navigateBack();
    await vi.waitFor(() => expect([selected(), front()]).toEqual(['closed', 'tab-plans']));
    expect(panes().right).toBe('hidden');
    await click('button[aria-label="Show right pane"]');
    expect(panes().right).toBe('shown');
    expect(front()).toBe('tab-plans');
  });

  it.each([
    ['a file', DASHBOARD, dashboardTab],
    ['a plan', `artifact:${PLAN}`, `plan:${PLAN}`],
  ])(
    'keeps a brand-new Chief of Staff’s pane closed with %s opened off screen, and persists hidden',
    async (_kind, document, tab) => {
      await start({ left: 'shown', right: 'shown', chief: document });
      // The agent's document comes in front quietly without opening a pane that has no open choice.
      await pressChief(tab);
      expect(panes()).toEqual({ left: 'shown', right: 'hidden' });
      // Saved as hidden so a restart won't pop the pane open just because the quiet tab was saved.
      expect(storage.get('river-pilot-pane-right-chief')).toBe('hidden');
    },
  );

  it('does not let an off-screen river-pilot-open-document reopen a thread whose pane the user closed', async () => {
    // Even while the currently visible thread has its right pane OPEN.
    await start({ left: 'shown', right: 'shown', chief: DASHBOARD, chiefPane: 'hidden' });
    await act(async () => {
      for (const listener of native.listeners.get('river-pilot-open-document') ?? [])
        listener({ payload: 'chief' });
    });
    expect(storage.get('river-pilot-pane-right-chief')).toBe('hidden');

    await pressChief(dashboardTab);
    expect(panes()).toEqual({ left: 'shown', right: 'hidden' });
    expect(storage.get('river-pilot-pane-right-chief')).toBe('hidden');

    // Explicitly opening the pane shows the refreshed dashboard.
    await click('button[aria-label="Show right pane"]');
    expect(panes().right).toBe('shown');
    expect(front()).toBe(`tab-${dashboardTab}`);
    expect(storage.get('river-pilot-pane-right-chief')).toBe('shown');
  });

  it('restores a thread’s open pane when jumped to by link or Chief of Staff shortcut', async () => {
    await start({ left: 'shown', right: 'hidden', chiefPane: 'shown' });
    await followLink();
    expect(panes()).toEqual({ left: 'shown', right: 'shown' });
    await pressChief();
    expect(panes()).toEqual({ left: 'shown', right: 'shown' });
  });
});

describe('one workspace pane choice for every thread', () => {
  it('closes and opens the sidebar in every thread at once', async () => {
    await start({ left: 'shown', right: 'hidden', perThread: false });
    await click('.message-content a[href="README.md"], a.file-reference[href="README.md"]');
    await vi.waitFor(() => expect(panes().right).toBe('shown'));
    // Open here, open in a thread that kept it closed.
    await click('[data-thread="closed"] .thread-select');
    await vi.waitFor(() => expect(selected()).toBe('closed'));
    expect(panes().right).toBe('shown');
    // Closed there, closed back here.
    await click('button[aria-label="Hide right pane"]');
    expect(panes().right).toBe('hidden');
    expect(storage.get('river-pilot-pane-shown')).toBe('hidden');
    await click('[data-thread="home"] .thread-select');
    await vi.waitFor(() => expect(selected()).toBe('home'));
    expect(panes().right).toBe('hidden');
    // The threads' own choices are untouched, for when they are kept per thread again.
    expect(storage.get('river-pilot-pane-right-closed')).toBe('hidden');
  });
});

describe('a move to another thread with the thread list closed', () => {
  it('keeps it closed for a link in the chat and for the Chief of Staff shortcut', async () => {
    await start({ left: 'hidden', right: 'shown' });
    await followLink();
    expect(panes().left).toBe('hidden');
    await click('[data-thread="home"] .thread-select');
    await vi.waitFor(() => expect(selected()).toBe('home'));
    await click('[data-link-kind="thread"][data-link-id="closed"]');
    await vi.waitFor(() => expect(selected()).toBe('closed'));
    expect(panes()).toEqual({ left: 'hidden', right: 'hidden' });
    await pressChief();
    expect(panes().left).toBe('hidden');
    expect(storage.get('river-pilot-pane-left')).toBe('hidden');
  });
});

describe('the workspace pane as tabs in the chat’s place', () => {
  it("brings the Chief of Staff's dashboard, opened off screen, in front of its chat without flipping its sidebar choice", async () => {
    await start({ left: 'shown', right: 'hidden', chiefPane: 'hidden', placement: 'takeover' });
    await pressChief();
    // No side pane opens here: the dashboard covers the chat, as any of the thread's documents.
    expect(panes().right).toBe('shown');
    // Leaving takeover for sidebar later still respects the thread's closed sidebar preference.
    expect(storage.get('river-pilot-pane-right-chief')).toBe('hidden');
  });
});

describe('what the user or an agent opens shows the closed workspace pane', () => {
  it('a file link in the chat', async () => {
    await start({ left: 'shown', right: 'hidden' });
    await click('.message-content a[href="README.md"], a.file-reference[href="README.md"]');
    await vi.waitFor(() => expect(panes().right).toBe('shown'));
    expect(selected()).toBe('home');
    expect(storage.get('river-pilot-pane-right-home')).toBe('shown');
  });

  it("a plan in another thread (even if its pane was closed), and a brief in this one, from the chat's chips", async () => {
    await start({ left: 'shown', right: 'hidden' });
    storage.set('river-pilot-pane-right-other', 'hidden');
    await vi.waitFor(() =>
      expect(
        container.querySelector(`[data-link-kind="plan"][data-link-id="${PLAN}"]`),
      ).not.toBeNull(),
    );
    await click(`[data-link-kind="plan"][data-link-id="${PLAN}"]`);
    await vi.waitFor(() => expect([selected(), front()]).toEqual(['other', `tab-plan:${PLAN}`]));
    expect(panes().right).toBe('shown');
    expect(storage.get('river-pilot-pane-right-other')).toBe('shown');

    await click('[data-thread="home"] .thread-select');
    await vi.waitFor(() => expect(selected()).toBe('home'));
    // Home's pane: closed, as the user left it.
    expect(panes().right).toBe('hidden');
    await click(`[data-link-kind="brief"][data-link-id="${BRIEF}"]`);
    await vi.waitFor(() => expect(front()).toBe(`tab-plan:${BRIEF}`));
    expect(selected()).toBe('home');
    expect(panes().right).toBe('shown');
    expect(storage.get('river-pilot-pane-right-home')).toBe('shown');
  });

  it("an agent's document, on screen", async () => {
    await start({ left: 'shown', right: 'hidden' });
    await act(async () => {
      for (const listener of native.listeners.get('river-pilot-open-document') ?? [])
        listener({ payload: 'home' });
    });
    await vi.waitFor(() => expect(panes().right).toBe('shown'));
    expect(storage.get('river-pilot-pane-right-home')).toBe('shown');
    await click('button[aria-label="Hide right pane"]');
    expect(panes().right).toBe('hidden');
    expect(storage.get('river-pilot-pane-right-home')).toBe('hidden');
  });

  it('a document asked for by path, as a link elsewhere asks', async () => {
    await start({ left: 'shown', right: 'hidden' });
    await act(async () =>
      window.dispatchEvent(
        new CustomEvent(OPEN_WORKSPACE_DOCUMENT, {
          detail: { document: 'README.md', threadId: 'home' } satisfies WorkspaceDocumentRequest,
        }),
      ),
    );
    await vi.waitFor(() => expect(panes().right).toBe('shown'));
    expect(storage.get('river-pilot-pane-right-home')).toBe('shown');
  });
});
