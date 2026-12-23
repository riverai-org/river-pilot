// @vitest-environment jsdom
/**
 * The workspace pane's shortcut (`toggle_record`) with the pane's tabs full size, in the chat's
 * place: it makes the pane a sidebar beside the chat, open, with the tab that was in front
 * showing there, whatever the thread chose before. As a sidebar it shows and hides it, and
 * never puts the tabs back in the chat's place. Its key, a key the user bound to it, the
 * palette and the menu bar all run the same command.
 *
 * The real window and workspace pane, on a fake host.
 */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { act as appAction } from '../src/api';
import { buildCommands } from '../src/commands';
import { runAction, send } from '../src/keys';
import { defaultConfig, type Config, type Item, type PlanSummary, type Thread } from '../src/types';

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

const BRIEF = 'b71ef000-0000-4000-8000-000000000004';
const PLANS: PlanSummary[] = [
  {
    id: BRIEF,
    threadId: 'home',
    kind: 'brief',
    title: 'Research state',
    summary: '',
    revision: 1,
    at: '2026-11-20T12:00:00Z',
  },
];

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
// What each document shows has its own tests; these are about where the pane shows.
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

/** A message in the home thread with a file link and a brief's chip. */
const message: Item = {
  id: 'links',
  seq: 1,
  threadId: 'home',
  kind: 'assistant',
  state: 'complete',
  text: `Read [the brief](brief:${BRIEF}).\n\nSee [README](README.md).`,
};

/** The file link in that message. */
const README = '.message-content a[href="README.md"], a.file-reference[href="README.md"]';

let container: HTMLDivElement;
let root: Root;
let storage: Map<string, string>;
const innerWidth = window.innerWidth;

/**
 * The window on the home thread, its pane's tabs `placement` (full size in the chat's place,
 * or a sidebar beside it), with the thread's own pane choice `right`, the Plans view open in a
 * tab behind the chat, and the shortcuts `keys` binds.
 */
async function start({
  placement,
  right,
  width = 1440,
  keys,
}: {
  placement: 'takeover' | 'beside';
  right: 'shown' | 'hidden';
  width?: number;
  keys?: Config['keybindings'];
}) {
  window.innerWidth = width;
  storage = new Map([
    ['river-pilot-selected', 'home'],
    ['river-pilot-pane-start', placement],
    ['river-pilot-pane-left', 'shown'],
    ['river-pilot-pane-right-home', right],
    [
      'river-pilot-workspace-home',
      JSON.stringify({ tabs: [{ id: 'plans', kind: 'plans' }], active: 'plans' }),
    ],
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
  const threads = [thread('home'), thread('other', { position: 1 })];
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
        config: {
          ...defaultConfig,
          defaultWorkspace: '/tmp/project',
          ...(keys && { keybindings: keys }),
        },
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
    if (command === 'usage_state') return { epoch: 1, reporting: false, pending: false, host: '' };
    if (command === 'classify_path')
      return { kind: 'file', path: `/tmp/project/${String(args?.path)}` };
    if (command === 'preview_document')
      return { kind: 'binary', path: `/tmp/project/${String(args?.path)}` };
    // Anything else the window asks for: nothing to show.
    return undefined;
  });
  await act(async () => root.render(<App />));
  // The pane comes with the snapshot, and the keys it binds.
  await vi.waitFor(() => {
    expect(container.querySelector(README)).not.toBeNull();
    expect(container.querySelector('.document-pane #tab-plans')).not.toBeNull();
  });
}

const app = () => container.querySelector<HTMLElement>('.app')!;
/** How the window shows the pane: its place, and whether it shows. */
const pane = () => ({ place: app().dataset.pane, right: app().dataset.right });
/** The tab in front in the workspace pane: none while the chat is in front of its tabs. */
const front = () =>
  container.querySelector('.document-pane [role="tab"][aria-selected="true"]')?.id ?? null;
/** Whether the chat takes input: covered by a tab in its place, it does not. */
const chatShows = () => !container.querySelector('main.conversation')!.hasAttribute('inert');

async function click(selector: string) {
  const target = container.querySelector<HTMLElement>(selector);
  expect(target, selector).not.toBeNull();
  await act(async () => target!.click());
}

/** Presses a chord on the window, as the keyboard does. */
const press = (init: KeyboardEventInit) =>
  act(async () => {
    document.body.dispatchEvent(
      new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init }),
    );
  });
/** The shortcut's default chord, `cmd+alt+b`: Control where there is no Command key. */
const pressDefault = () => press({ key: '∫', code: 'KeyB', ctrlKey: true, altKey: true });

/** Each way the command runs: its key, a key the user bound to it, the palette, the menu bar. */
const ways: [string, Config['keybindings'] | undefined, () => Promise<void>][] = [
  ['its key', undefined, pressDefault],
  [
    'a key the user bound to it',
    {
      chords: { toggle_record: ['cmd+shift+b'] },
      bindings: { toggle_record: ['mod+shift+b'] },
      errors: [],
    },
    () => press({ key: 'B', code: 'KeyB', ctrlKey: true, shiftKey: true }),
  ],
  [
    'the palette',
    undefined,
    () =>
      act(async () =>
        buildCommands({
          config: defaultConfig,
          thread: undefined,
          split: false,
          refreshThread() {},
          refreshAll() {},
        })
          .find((command) => command.id === 'toggle_record')!
          .run(),
      ),
  ],
  ['the menu bar', undefined, () => act(async () => send('toggle_record'))],
];

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  sessionStorage.clear();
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

describe('with the tabs full size in the chat’s place', () => {
  it('opens the sidebar when the strip’s button moves the tabs there, with the chat in front', async () => {
    await start({ placement: 'takeover', right: 'hidden' });
    await click('.document-pane .chat-tab');
    expect(pane()).toEqual({ place: 'takeover', right: 'hidden' });
    await click('.document-pane [aria-label="Show tabs in a sidebar"]');
    // Not a closed sidebar that leaves nothing of the tabs on screen.
    expect(pane()).toEqual({ place: 'beside', right: 'shown' });
    expect(container.querySelector('.document-pane #tab-plans')).not.toBeNull();
  });

  it.each(ways)(
    'opens the pane as a sidebar beside the chat, from %s',
    async (_way, keys, toggle) => {
      // The thread's pane was closed before the tabs went full size. It comes up with its
      // tab in front, full size; the strip's first tab brings its chat in front.
      await start({ placement: 'takeover', right: 'hidden', keys });
      expect(pane()).toEqual({ place: 'takeover', right: 'shown' });
      await click('.document-pane .chat-tab');
      expect(pane()).toEqual({ place: 'takeover', right: 'hidden' });
      expect(chatShows()).toBe(true);
      expect(front()).toBeNull();

      await toggle();
      expect(pane()).toEqual({ place: 'beside', right: 'shown' });
      expect(chatShows()).toBe(true);
      // The chat was the place in front, which names no document: the sidebar opens on its
      // own page, with the thread's tabs in its strip.
      expect(front()).toBeNull();
      expect(container.querySelector('.document-pane #tab-plans')).not.toBeNull();
      expect(
        container.querySelector('.document-pane [aria-label="Workspace views"]'),
      ).not.toBeNull();
      // A sidebar from now on, open in every thread, after a restart too.
      expect(storage.get('river-pilot-pane-start')).toBe('beside');
      expect(storage.get('river-pilot-pane-shown')).toBe('shown');
      expect(app().style.gridTemplateColumns).toMatch(/1px minmax\(240px,\d+px\)$/);
    },
  );

  it.each([
    ['a view', '#tab-plans', 'tab-plans'],
    ['a file', README, 'tab-file:/tmp/project/README.md'],
    ['a brief', `[data-link-kind="brief"][data-link-id="${BRIEF}"]`, `tab-plan:${BRIEF}`],
  ])(
    'shows %s that was in front in the sidebar, beside the chat, as it was',
    async (_kind, opens, tab) => {
      await start({ placement: 'takeover', right: 'hidden' });
      await click(opens);
      await vi.waitFor(() => expect(front()).toBe(tab));
      // The document covers the chat.
      expect(pane()).toEqual({ place: 'takeover', right: 'shown' });
      expect(chatShows()).toBe(false);
      const panel = document.getElementById(`panel-${tab.slice('tab-'.length)}`);
      expect(panel).not.toBeNull();
      const reads = native.invoke.mock.calls.length;

      await pressDefault();
      expect(pane()).toEqual({ place: 'beside', right: 'shown' });
      expect(front()).toBe(tab);
      expect(chatShows()).toBe(true);
      // The same document, not read again or drawn anew.
      expect(document.getElementById(`panel-${tab.slice('tab-'.length)}`)).toBe(panel);
      expect(
        native.invoke.mock.calls
          .slice(reads)
          .filter(([command]) => ['preview_document', 'classify_path'].includes(command)),
      ).toEqual([]);
    },
  );

  it('keeps going between the chat and its tab in a window with no room for a sidebar', async () => {
    await start({ placement: 'takeover', right: 'hidden', width: 900 });
    expect(app().dataset.layout).toBe('medium');
    expect(pane()).toEqual({ place: 'takeover', right: 'shown' });
    await pressDefault();
    expect(pane()).toEqual({ place: 'takeover', right: 'hidden' });
    expect(chatShows()).toBe(true);
    await pressDefault();
    expect(pane()).toEqual({ place: 'takeover', right: 'shown' });
    expect(front()).toBe('tab-plans');
    expect(storage.get('river-pilot-pane-start')).toBe('takeover');
  });
});

describe('with the tabs in a sidebar beside the chat', () => {
  it.each(ways)(
    'hides the open sidebar and shows it again, from %s',
    async (_way, keys, toggle) => {
      await start({ placement: 'beside', right: 'shown', keys });
      expect(pane()).toEqual({ place: 'beside', right: 'shown' });
      await toggle();
      expect(pane()).toEqual({ place: 'beside', right: 'hidden' });
      expect(storage.get('river-pilot-pane-shown')).toBe('hidden');
      await toggle();
      expect(pane()).toEqual({ place: 'beside', right: 'shown' });
      expect(storage.get('river-pilot-pane-shown')).toBe('shown');
      expect(front()).toBe('tab-plans');
      // It never puts the tabs back in the chat's place.
      expect(storage.get('river-pilot-pane-start')).toBe('beside');
    },
  );

  it('shows a closed sidebar', async () => {
    await start({ placement: 'beside', right: 'hidden' });
    await pressDefault();
    expect(pane()).toEqual({ place: 'beside', right: 'shown' });
  });

  it('goes on showing and hiding it once the shortcut took the tabs out of the chat’s place', async () => {
    await start({ placement: 'takeover', right: 'shown' });
    const seen = [pane()];
    for (let press = 0; press < 3; press++) {
      await pressDefault();
      seen.push(pane());
    }
    expect(seen).toEqual([
      { place: 'takeover', right: 'shown' },
      { place: 'beside', right: 'shown' },
      { place: 'beside', right: 'hidden' },
      { place: 'beside', right: 'shown' },
    ]);
  });
});

it('runs from the palette while a page has the main pane, and opens the thread beside it', async () => {
  await start({ placement: 'takeover', right: 'hidden' });
  await click('.destinations [data-destination="history"]');
  await vi.waitFor(() =>
    expect(container.querySelector('.conversation .destination-page')).not.toBeNull(),
  );
  await act(async () => void runAction('toggle_record'));
  expect(container.querySelector('.conversation .destination-page')).toBeNull();
  expect(pane()).toEqual({ place: 'beside', right: 'shown' });
  expect(chatShows()).toBe(true);
});

it.each(['history', 'prs'])(
  'keeps the title-bar right-pane button working on the %s page, with the tabs expanded',
  async (destination) => {
    await start({ placement: 'takeover', right: 'hidden' });
    await click(`.destinations [data-destination="${destination}"]`);
    await vi.waitFor(() =>
      expect(container.querySelector('.conversation .destination-page')).not.toBeNull(),
    );
    // The expanded strip is away while a page has the main pane, so the button is not disabled:
    // it brings the workspace back, beside the chat.
    const button = container.querySelector<HTMLButtonElement>(
      '.title-bar button[aria-label="Show right pane"]',
    )!;
    expect(button.disabled).toBe(false);
    await click('.title-bar button[aria-label="Show right pane"]');
    expect(container.querySelector('.conversation .destination-page')).toBeNull();
    expect(pane()).toEqual({ place: 'beside', right: 'shown' });
  },
);

it('disables the title-bar right-pane button while the tabs are expanded, and expands an open sidebar tab in front', async () => {
  await start({ placement: 'takeover', right: 'hidden' });
  await click('.document-pane .chat-tab');
  expect(pane()).toEqual({ place: 'takeover', right: 'hidden' });
  // Expanded, there is no sidebar to show: the title bar's button is disabled, and the strip's
  // moves the tabs to a sidebar.
  const sidebarButton = () =>
    container.querySelector<HTMLButtonElement>('.title-bar button[aria-label$="right pane"]')!;
  expect(sidebarButton().disabled).toBe(true);
  await click('.document-pane [aria-label="Show tabs in a sidebar"]');
  expect(sidebarButton().disabled).toBe(false);
  expect(pane()).toEqual({ place: 'beside', right: 'shown' });
  expect(chatShows()).toBe(true);
  // Clicking Expand on a sidebar with an open tab expands that tab full-width rather than hiding it.
  await click('.document-pane #tab-plans');
  expect(front()).toBe('tab-plans');
  await click('.document-pane [aria-label="Show tabs above the chat"]');
  expect(pane()).toEqual({ place: 'takeover', right: 'shown' });
  expect(front()).toBe('tab-plans');
  expect(chatShows()).toBe(false);
  // Expanded again, the title bar's button is disabled; the strip's docks the tabs.
  expect(sidebarButton().disabled).toBe(true);
  await click('.document-pane [aria-label="Show tabs in a sidebar"]');
  expect(pane()).toEqual({ place: 'beside', right: 'shown' });
  expect(front()).toBe('tab-plans');
  expect(chatShows()).toBe(true);
  // Closing the last tab in the sidebar and expanding keeps the chat in front immediately.
  await click('.document-pane #tab-plans ~ .close-tab');
  expect(front()).toBeNull();
  await click('.document-pane [aria-label="Show tabs above the chat"]');
  expect(pane()).toEqual({ place: 'takeover', right: 'hidden' });
  expect(chatShows()).toBe(true);
});
