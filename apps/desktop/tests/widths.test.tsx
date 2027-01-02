// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { useState } from 'react';
import { App } from '../src/App';
import { PaneStartChoice } from '../src/Settings';
import { act as appAction, backend } from '../src/api';
import { useEscape } from '../src/hooks';
import {
  CONVERSATION_MIN,
  layoutMode,
  THREAD_SHEET_BELOW,
  useLayoutMode,
  useSheets,
  WORKSPACE_SHEET_BELOW,
} from '../src/layoutMode';
import * as layoutMotion from '../src/layoutMotion';
import { defaultConfig, type NeedsHuman, type Thread } from '../src/types';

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
// The pane's own views have their own tests. This one is a pane with one
// control, which opens a document in it as the real pane's controls do.
vi.mock('../src/RecordPane', () => ({
  RecordPane: ({
    reveal,
    showChat,
    takeover,
    placePane,
  }: {
    reveal(): void;
    showChat(): void;
    takeover: boolean;
    placePane(placement: 'beside' | 'takeover'): void;
  }) => (
    <aside className="document-pane">
      <button className="open-document" onClick={reveal}>
        Open a document
      </button>
      <button className="show-chat" onClick={showChat}>
        Chat
      </button>
      <button className="place" onClick={() => placePane(takeover ? 'beside' : 'takeover')}>
        Sidebar or tabs
      </button>
    </aside>
  ),
}));
vi.mock('../src/Activity', () => ({ Activity: () => null }));
vi.mock('../src/StatusBoard', () => ({ StatusBoard: () => null }));
vi.mock('../src/PullRequests', () => ({ PullRequests: () => null }));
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
let storage: Map<string, string>;
let notification: { threadId: string; itemId: string } | null;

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

const waiting: NeedsHuman[] = ['question', 'approval'].map((kind) => ({
  id: kind,
  kind: kind as NeedsHuman['kind'],
  dismissed: false,
  version: 'v1',
  threadId: 'home',
  threadTitle: 'home',
  title: kind,
  url: 'thread:home',
  since: '2026-11-17T12:00:00Z',
}));

async function start({ mirror = false, needsHuman = [] as NeedsHuman[] } = {}) {
  const threads = [thread('home'), thread('other')];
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
    if (command === 'views') return { outstandingRequests: [], closable: [] };
    if (command === 'snapshot')
      return {
        warps: [],
        welcome: { threadId: null, dismissed: true },
        config: { ...defaultConfig, defaultWorkspace: '/tmp/project', layout: { mirror } },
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
    if (command === 'take_notification_target') return notification;
    throw new Error(`Unexpected IPC command: ${command}`);
  });
  await act(async () => root.render(<App />));
  await vi.waitFor(() => expect(container.querySelector('[data-thread="other"]')).not.toBeNull());
  // The mirror setting arrives with the snapshot.
  await vi.waitFor(() => expect(app().dataset.mirror).toBe(String(mirror)));
}

const app = () => container.querySelector<HTMLElement>('.app')!;
const shape = () => ({
  layout: app().dataset.layout,
  sheet: app().dataset.sheet,
  left: app().dataset.left,
  right: app().dataset.right,
});
const columns = () => app().style.gridTemplateColumns.replace(/\s+/g, ' ');
/** What the user chose: the two widths, the thread list, and each thread's workspace pane. */
const chosen = () =>
  [...storage].filter(([key]) => /^river-pilot-(left|right|pane-)/.test(key)).sort();
const resizeTo = (width: number) =>
  act(async () => {
    window.innerWidth = width;
    window.dispatchEvent(new Event('resize'));
  });
const button = (label: string) =>
  container.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`)!;
/** A click from the pointer; `element.click()` is what Enter and Space send. */
const point = (element: Element) =>
  act(async () => {
    element.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, detail: 1 }));
  });
const key = (element: HTMLElement) => act(async () => element.click());
const escape = () =>
  act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
  });
const choose = (id: string) =>
  point(container.querySelector(`[data-thread="${id}"] .thread-select`)!);
const toggleCount = () =>
  container.querySelector('.title-bar .destination-count')?.textContent ?? null;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  sessionStorage.clear();
  // Most of these are about the pane as a sidebar; it starts as tabs in the chat's place.
  // The user left the workspace pane open; with no choice it starts closed.
  storage = new Map([
    ['river-pilot-selected', 'home'],
    ['river-pilot-pane-start', 'beside'],
    ['river-pilot-pane-right', 'shown'],
    // The pane was asked beside the chat, which a window without room for it shows as a sheet.
  ]);
  notification = null;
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
  // jsdom has neither: revealing a transcript item escapes its id for a
  // selector, and scrolls its thread's row into view.
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  Element.prototype.scrollIntoView = () => {};
  vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  vi.mocked(backend).mockImplementation(async (method: string) =>
    method === 'attach' ? { state: 'local' } : { docs: [], skills: [], invalidSkills: [] },
  );
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  layoutMotion.settleLayoutMotion();
  await act(async () => root.unmount());
  container.remove();
  window.innerWidth = 1440;
  native.listeners.clear();
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('picks the layout at the two thresholds', () => {
  expect(layoutMode(WORKSPACE_SHEET_BELOW)).toBe('wide');
  expect(layoutMode(WORKSPACE_SHEET_BELOW - 1)).toBe('medium');
  expect(layoutMode(THREAD_SHEET_BELOW)).toBe('medium');
  expect(layoutMode(THREAD_SHEET_BELOW - 1)).toBe('narrow');
  // The window's least width, set in `tauri.conf.json`.
  expect(layoutMode(420)).toBe('narrow');
});

it('renders again only when a resize crosses a threshold', async () => {
  let renders = 0;
  function Probe() {
    renders += 1;
    return <output>{useLayoutMode()}</output>;
  }
  await act(async () => root.render(<Probe />));
  const output = () => container.querySelector('output')!.textContent;
  expect(output()).toBe('wide');
  const first = renders;
  for (const width of [1400, 1250, WORKSPACE_SHEET_BELOW]) await resizeTo(width);
  expect(renders).toBe(first);
  await resizeTo(WORKSPACE_SHEET_BELOW - 1);
  expect(output()).toBe('medium');
  const second = renders;
  expect(second).toBeGreaterThan(first);
  for (const width of [1000, 900, THREAD_SHEET_BELOW]) await resizeTo(width);
  expect(renders).toBe(second);
  await resizeTo(480);
  expect(output()).toBe('narrow');
});

it('turns the workspace pane into a sheet under 1,100 px and keeps the conversation readable', async () => {
  storage.set('river-pilot-left', '400');
  storage.set('river-pilot-right', '500');
  await start();
  expect(shape()).toEqual({ layout: 'wide', sheet: undefined, left: 'shown', right: 'shown' });
  expect(columns()).toContain('500px');
  await resizeTo(900);
  // The pane has no column, and the thread list gives way to the conversation.
  expect(shape()).toEqual({ layout: 'medium', sheet: undefined, left: 'shown', right: 'hidden' });
  expect(columns()).toBe(`minmax(200px,400px) 1px minmax(${CONVERSATION_MIN}px,1fr) 0 0`);
  await point(button('Show right pane'));
  expect(shape()).toMatchObject({ sheet: 'workspace', right: 'shown' });
  // Open, it is still not a column: the conversation keeps its width underneath.
  expect(columns()).toBe(`minmax(200px,400px) 1px minmax(${CONVERSATION_MIN}px,1fr) 0 0`);
  await point(button('Hide right pane'));
  expect(shape()).toMatchObject({ sheet: undefined, right: 'hidden' });
});

it("with no choice, puts the pane's tabs in the chat's place and keeps the sidebar button when wide", async () => {
  storage.delete('river-pilot-pane-start');
  storage.set('river-pilot-left', '400');
  storage.set('river-pilot-right', '500');
  await start();
  const placement = () => container.querySelector<HTMLElement>('.app')!.dataset.pane;
  expect(placement()).toBe('takeover');
  // A thread whose place in history names no document comes up with its chat in front, while
  // keeping the right-sidebar toggle in the title bar on windows wide enough for a sidebar.
  expect(shape()).toMatchObject({ layout: 'wide', sheet: undefined, right: 'hidden' });
  expect(container.querySelector('main.conversation')!.hasAttribute('inert')).toBe(false);
  expect(columns()).not.toContain('500px');
  // Expanded, there is no sidebar to show, so its button is disabled.
  expect(button('Show right pane').disabled).toBe(true);
  // A document opened there covers the chat; the strip's Chat tab brings the chat back.
  await point(container.querySelector<HTMLElement>('.open-document')!);
  expect(shape()).toMatchObject({ sheet: undefined, right: 'shown' });
  await point(container.querySelector<HTMLElement>('.show-chat')!);
  expect(shape()).toMatchObject({ sheet: undefined, right: 'hidden' });
  expect(placement()).toBe('takeover');
  await point(container.querySelector<HTMLElement>('.open-document')!);
  expect(shape()).toMatchObject({ sheet: undefined, right: 'shown' });
  expect(button('Show right pane').disabled).toBe(true);
  await resizeTo(900);
  expect(placement()).toBe('takeover');
  expect(shape()).toMatchObject({ layout: 'medium', sheet: undefined, right: 'shown' });
  expect(container.querySelector('button[aria-label*="right pane"]')).toBeNull();
  expect(columns()).toBe(`minmax(200px,400px) 1px minmax(${CONVERSATION_MIN}px,1fr) 0 0`);
});

it('persists tabs vs sidebar from both the tab strip and settings across restarts', async () => {
  storage.delete('river-pilot-pane-start');
  storage.set('river-pilot-left', '400');
  storage.set('river-pilot-right', '500');
  const mountWithPicker = async () => {
    await start();
    await act(async () =>
      root.render(
        <>
          <App />
          <PaneStartChoice />
        </>,
      ),
    );
    await vi.waitFor(() => expect(container.querySelector('[data-thread="other"]')).not.toBeNull());
  };
  const restart = async () => {
    await act(async () => root.unmount());
    sessionStorage.clear();
    root = createRoot(container);
    await mountWithPicker();
  };
  await mountWithPicker();
  const placement = () => container.querySelector<HTMLElement>('.app')!.dataset.pane;
  const place = () => container.querySelector<HTMLElement>('.place')!;
  const pickerTiles = () =>
    container.querySelectorAll<HTMLButtonElement>(
      '[role="radiogroup"][aria-label="Files and views open as"] [role="radio"]',
    );
  const pickerChecked = () =>
    [...pickerTiles()].map((tile) => tile.getAttribute('aria-checked') === 'true');

  expect(placement()).toBe('takeover');
  expect(pickerChecked()).toEqual([true, false]);

  // Toggle from the tab strip to sidebar: persists to localStorage and updates Settings.
  await point(place());
  expect(placement()).toBe('beside');
  expect(localStorage.getItem('river-pilot-pane-start')).toBe('beside');
  expect(sessionStorage.getItem('river-pilot-pane-placement')).toBeNull();
  expect(pickerChecked()).toEqual([false, true]);
  expect(shape()).toMatchObject({ layout: 'wide', right: 'shown' });
  expect(columns()).toContain('500px');

  // Simulated River Pilot restart clears sessionStorage; sidebar choice survives.
  await restart();
  expect(placement()).toBe('beside');
  expect(pickerChecked()).toEqual([false, true]);
  expect(shape()).toMatchObject({ layout: 'wide', right: 'shown' });
  expect(columns()).toContain('500px');

  await point(button('Hide right pane'));
  expect(shape()).toMatchObject({ right: 'hidden' });
  await point(button('Show right pane'));

  // Toggle back to tabs from the tab strip: persists across restart and updates Settings,
  // while keeping the title bar's sidebar button available to reopen the sidebar.
  await point(place());
  expect(placement()).toBe('takeover');
  expect(localStorage.getItem('river-pilot-pane-start')).toBe('takeover');
  expect(pickerChecked()).toEqual([true, false]);
  expect(button('Show right pane')).not.toBeNull();

  await restart();
  expect(placement()).toBe('takeover');
  expect(pickerChecked()).toEqual([true, false]);

  // Choosing Sidebar or Tabs in Settings persists and updates live layout immediately.
  await act(async () => pickerTiles()[1].click());
  expect(localStorage.getItem('river-pilot-pane-start')).toBe('beside');
  expect(placement()).toBe('beside');
  expect(columns()).toContain('500px');

  await act(async () => pickerTiles()[0].click());
  expect(localStorage.getItem('river-pilot-pane-start')).toBe('takeover');
  expect(placement()).toBe('takeover');
  expect(button('Show right pane')).not.toBeNull();
});

it('closes a sheet on Escape, on its close control, and on a click on the conversation', async () => {
  await start();
  await resizeTo(900);
  const open = async () => {
    await point(button('Show right pane'));
    expect(shape().sheet).toBe('workspace');
  };
  await open();
  await escape();
  expect(shape()).toMatchObject({ sheet: undefined, right: 'hidden' });
  await open();
  await point(button('Close workspace pane'));
  expect(shape().sheet).toBeUndefined();
  await open();
  await point(container.querySelector('.sheet-scrim')!);
  expect(shape().sheet).toBeUndefined();
  // Nothing is left over the conversation to take the next click.
  expect(container.querySelector('.sheet-scrim')).toBeNull();
  expect(container.querySelector('.sheet-close')).toBeNull();
});

it('leaves Escape to a dialog or menu open over the sheet', async () => {
  const closed: string[] = [];
  function Probe() {
    const [menu, setMenu] = useState(false);
    const [mode] = useState(() => layoutMode(900));
    const sheets = useSheets(mode, 'home', false, { current: container });
    useEscape(menu, () => {
      closed.push('menu');
      setMenu(false);
    });
    return (
      <>
        <button className="sheet" onClick={() => sheets.show('workspace', 'home', false)} />
        <button className="menu" onClick={() => setMenu(true)} />
        <output>{sheets.open ?? 'none'}</output>
      </>
    );
  }
  await act(async () => root.render(<Probe />));
  const output = () => container.querySelector('output')!.textContent;
  await point(container.querySelector('.sheet')!);
  await point(container.querySelector('.menu')!);
  await escape();
  expect(closed).toEqual(['menu']);
  expect(output()).toBe('workspace');
  await escape();
  expect(output()).toBe('none');
});

it('keeps the stored widths and pane choices through every layout and back', async () => {
  storage.set('river-pilot-left', '240');
  storage.set('river-pilot-right', '500');
  storage.set('river-pilot-pane-right-other', 'hidden');
  await start();
  const before = { shape: shape(), columns: columns(), chosen: chosen() };
  expect(before.columns).toBe('minmax(200px,240px) 1px minmax(280px,1fr) 1px minmax(240px,500px)');

  await resizeTo(900);
  await point(button('Show right pane'));
  await point(container.querySelector('.open-document')!);
  await escape();
  await resizeTo(480);
  expect(shape()).toEqual({ layout: 'narrow', sheet: undefined, left: 'hidden', right: 'hidden' });
  expect(columns()).toBe('0 0 minmax(0px,1fr) 0 0');
  await point(button('Show left pane'));
  await choose('other');
  // A document opened in a thread whose pane the user hid opens its sheet, not its column.
  await point(container.querySelector('.open-document')!);
  expect(shape().sheet).toBe('workspace');
  await point(button('Hide right pane'));
  await point(button('Show left pane'));
  await choose('home');
  expect(chosen()).toEqual(before.chosen);

  await resizeTo(1440);
  expect({ shape: shape(), columns: columns(), chosen: chosen() }).toEqual(before);
  await choose('other');
  expect(shape()).toMatchObject({ layout: 'wide', right: 'hidden' });
});

it('forgets an open sheet when the window changes layout', async () => {
  await start();
  await resizeTo(900);
  await point(button('Show right pane'));
  await resizeTo(1440);
  expect(shape()).toEqual({ layout: 'wide', sheet: undefined, left: 'shown', right: 'shown' });
  await resizeTo(900);
  expect(shape()).toMatchObject({ sheet: undefined, right: 'hidden' });
});

it('opens the thread list as a sheet in one column, and closes it when a thread is chosen', async () => {
  await start({ needsHuman: waiting });
  // In three columns the thread list shows what waits; its toggle carries no count.
  expect(toggleCount()).toBeNull();
  await resizeTo(480);
  expect(shape()).toEqual({ layout: 'narrow', sheet: undefined, left: 'hidden', right: 'hidden' });
  expect(toggleCount()).toBe('2');
  const count = container.querySelector('.title-bar .destination-count')!;
  expect(count.previousElementSibling).toBe(button('Show left pane'));

  await point(button('Show left pane'));
  expect(shape()).toMatchObject({ sheet: 'threads', left: 'shown' });
  // The list shows the count itself now.
  expect(toggleCount()).toBeNull();
  await choose('other');
  expect(shape()).toMatchObject({ sheet: undefined, left: 'hidden' });
  expect(container.querySelector('[data-thread="other"].selected')).not.toBeNull();

  // Choosing the thread already open closes it too.
  await point(button('Show left pane'));
  await choose('other');
  expect(shape().sheet).toBeUndefined();

  await point(button('Show left pane'));
  await point(container.querySelector('.destinations [data-destination="history"]')!);
  expect(shape().sheet).toBeUndefined();
  expect(
    container.querySelector<HTMLElement>('.conversation .destination-page')?.dataset.destination,
  ).toBe('history');
});

it('closes the sheet when something opens a place in the conversation under it', async () => {
  await start();
  await resizeTo(900);
  await point(button('Show right pane'));
  expect(shape().sheet).toBe('workspace');
  notification = { threadId: 'home', itemId: 'reply-1' };
  await act(async () => native.listeners.get('river-pilot-open-notification')!({ payload: null }));
  await vi.waitFor(() => expect(shape().sheet).toBeUndefined());
  expect(container.querySelector('.sheet-scrim')).toBeNull();
});

it('brings the chat in front of a tab in its place when something opens a place in it', async () => {
  storage.set('river-pilot-pane-start', 'takeover');
  await start();
  await point(container.querySelector<HTMLElement>('.open-document')!);
  expect(shape()).toMatchObject({ right: 'shown' });
  expect(container.querySelector('main.conversation')!.hasAttribute('inert')).toBe(true);
  notification = { threadId: 'home', itemId: 'reply-1' };
  await act(async () => native.listeners.get('river-pilot-open-notification')!({ payload: null }));
  await vi.waitFor(() => expect(shape()).toMatchObject({ right: 'hidden' }));
  // The strip stays up; only the chat is in front, and takes input again.
  expect(container.querySelector('main.conversation')!.hasAttribute('inert')).toBe(false);
});

it('shows one sheet at a time', async () => {
  await start();
  await resizeTo(480);
  await point(button('Show left pane'));
  await point(button('Show right pane'));
  expect(shape()).toMatchObject({ sheet: 'workspace', left: 'hidden', right: 'shown' });
  await point(button('Show left pane'));
  expect(shape()).toMatchObject({ sheet: 'threads', left: 'shown', right: 'hidden' });
});

it('moves focus into a sheet a key opened, and back to that control when it closes', async () => {
  await start();
  await resizeTo(900);
  const toggle = button('Show right pane');
  const pane = container.querySelector('.document-pane')!;
  toggle.focus();
  await key(toggle);
  expect(pane.contains(document.activeElement)).toBe(true);
  await escape();
  expect(document.activeElement).toBe(toggle);

  // The pointer leaves focus where it was, and so does closing.
  const composer = document.createElement('textarea');
  container.append(composer);
  composer.focus();
  await point(toggle);
  expect(document.activeElement).toBe(composer);
  await escape();
  expect(document.activeElement).toBe(composer);
  composer.remove();
});

it('keeps focus where the user put it while a sheet closes', async () => {
  await start();
  await resizeTo(900);
  const toggle = button('Show right pane');
  toggle.focus();
  await key(toggle);
  const elsewhere = container.querySelector<HTMLButtonElement>(
    '[data-thread="home"] .thread-select',
  )!;
  elsewhere.focus();
  await escape();
  expect(shape().sheet).toBeUndefined();
  expect(document.activeElement).toBe(elsewhere);
});

it('gives a destination the whole width beside the thread list, and the whole window in one column', async () => {
  storage.set('river-pilot-left', '240');
  await start();
  const history = () => container.querySelector('.destinations [data-destination="history"]')!;
  await resizeTo(900);
  await point(button('Show right pane'));
  await point(history());
  // The sheet closes for the page; nothing is left beside or over it.
  expect(shape()).toEqual({ layout: 'medium', sheet: undefined, left: 'shown', right: 'hidden' });
  expect(columns()).toBe(`minmax(200px,240px) 1px minmax(${CONVERSATION_MIN}px,1fr) 0 0`);
  expect(container.querySelector('.conversation .destination-page')).not.toBeNull();
  // The workspace toggle leaves the page for the thread, with its pane open.
  await point(button('Show right pane'));
  expect(container.querySelector('.conversation .destination-page')).toBeNull();
  expect(shape()).toMatchObject({ sheet: 'workspace', right: 'shown' });

  await point(history());
  await resizeTo(480);
  expect(shape()).toEqual({ layout: 'narrow', sheet: undefined, left: 'hidden', right: 'hidden' });
  expect(columns()).toBe('0 0 minmax(0px,1fr) 0 0');
  expect(container.querySelector('.conversation .destination-page')).not.toBeNull();
});

it("ends the title bar with the focused thread's actions, the phone button, then the pane's button", async () => {
  await start();
  const end = container.querySelector('.title-side.end')!;
  expect([...end.children].map((child) => child.className)).toEqual([
    'workspace-chat-actions title-thread-actions',
    'pane-toggle phones-button',
    'pane-toggle',
  ]);
});

it('works mirrored: the same sheets, from the opposite toggles and sides', async () => {
  storage.set('river-pilot-left', '240');
  storage.set('river-pilot-right', '500');
  await start({ mirror: true, needsHuman: waiting });
  const before = { columns: columns(), chosen: chosen() };
  expect(before.columns).toBe('minmax(240px,500px) 1px minmax(280px,1fr) 1px minmax(200px,240px)');

  await resizeTo(900);
  expect(columns()).toBe(`0 0 minmax(${CONVERSATION_MIN}px,1fr) 1px minmax(200px,240px)`);
  // Mirrored, the left toggle is the workspace pane's.
  await point(button('Show left pane'));
  expect(shape()).toMatchObject({ sheet: 'workspace', right: 'shown' });
  await escape();

  await resizeTo(480);
  expect(columns()).toBe('0 0 minmax(0px,1fr) 0 0');
  const count = container.querySelector('.title-side.end .destination-count')!;
  expect(count.textContent).toBe('2');
  expect(count.nextElementSibling).toBe(button('Show right pane'));
  await point(button('Show right pane'));
  expect(shape()).toMatchObject({ sheet: 'threads', left: 'shown' });
  await choose('other');
  expect(shape().sheet).toBeUndefined();

  await choose('home');
  await resizeTo(1440);
  expect({ columns: columns(), chosen: chosen() }).toEqual(before);
});

const pointer = (target: EventTarget, type: string, clientX: number) =>
  act(async () => {
    target.dispatchEvent(
      new PointerEvent(type, {
        bubbles: true,
        cancelable: true,
        pointerId: 1,
        isPrimary: true,
        button: 0,
        clientX,
      }),
    );
  });

async function startDrag(label: string) {
  const splitter = container.querySelector<HTMLElement>(`.splitter[aria-label="${label}"]`)!;
  splitter.setPointerCapture = () => {};
  splitter.hasPointerCapture = () => false;
  await pointer(splitter, 'pointerdown', 300);
  return splitter;
}

it.each([false, true])(
  'holds the sidebar at its minimum until dragged past it (mirror: %s)',
  async (mirror) => {
    storage.set('river-pilot-left', '300');
    await start({ mirror });
    Object.defineProperty(app(), 'clientWidth', { value: 1440 });
    vi.spyOn(container.querySelector('.sidebar')!, 'getBoundingClientRect').mockReturnValue(
      new DOMRect(0, 0, 300, 800),
    );
    const splitter = await startDrag('Resize sidebar');
    const dragTo = (width: number) => pointer(window, 'pointermove', mirror ? 600 - width : width);
    await dragTo(240);
    expect(columns()).toContain('minmax(200px,240px)');
    await dragTo(101);
    expect(columns()).toContain('minmax(200px,200px)');
    expect(shape().left).toBe('shown');
    await dragTo(100);
    expect(shape()).toMatchObject({ left: 'hidden', right: 'shown' });
    expect(storage.get('river-pilot-pane-left')).toBe('hidden');
    expect(splitter.hasAttribute('data-dragging')).toBe(false);
    expect(document.querySelector('.resize-shield')).toBeNull();
    await pointer(window, 'pointerup', 300);
    await point(button(mirror ? 'Show right pane' : 'Show left pane'));
    expect(shape().left).toBe('shown');
    expect(columns()).toContain('minmax(200px,200px)');
  },
);

it.each([false, true])(
  'holds the workspace pane at its minimum until dragged past it (mirror: %s)',
  async (mirror) => {
    storage.set('river-pilot-right', '400');
    await start({ mirror });
    Object.defineProperty(app(), 'clientWidth', { value: 1440 });
    vi.spyOn(container.querySelector('.document-pane')!, 'getBoundingClientRect').mockReturnValue(
      new DOMRect(mirror ? 0 : 1040, 0, 400, 800),
    );
    const splitter = await startDrag('Resize document pane');
    const dragTo = (width: number) =>
      pointer(window, 'pointermove', mirror ? 300 - (400 - width) : 300 + (400 - width));
    await dragTo(300);
    expect(columns()).toContain('minmax(240px,300px)');
    await dragTo(141);
    expect(columns()).toContain('minmax(240px,240px)');
    expect(shape().right).toBe('shown');
    await dragTo(140);
    expect(shape()).toMatchObject({ left: 'shown', right: 'hidden' });
    expect(storage.get('river-pilot-pane-shown')).toBe('hidden');
    expect(storage.get('river-pilot-right')).toBe('240');
    expect(splitter.hasAttribute('data-dragging')).toBe(false);
    expect(document.querySelector('.resize-shield')).toBeNull();
    await pointer(window, 'pointerup', 300);
    await point(button(mirror ? 'Show left pane' : 'Show right pane'));
    expect(shape().right).toBe('shown');
    expect(columns()).toContain('minmax(240px,240px)');
  },
);

// The same pointerdown can queue a frame for the transcript's quote button.
// Count and advance only the frames the pane slide requests.
function trackSlide() {
  vi.stubGlobal('matchMedia', () => ({
    matches: false,
    addEventListener() {},
    removeEventListener() {},
  }));
  // Use whole milliseconds so the midpoint and end are exact after subtraction.
  const started = Math.ceil(performance.now());
  vi.spyOn(performance, 'now').mockReturnValue(started);
  const frames = new Map<number, FrameRequestCallback>();
  let nextFrame = 1;
  const provider: AnimationFrameProvider = {
    requestAnimationFrame(callback) {
      const id = nextFrame++;
      frames.set(id, callback);
      return id;
    },
    cancelAnimationFrame(id) {
      frames.delete(id);
    },
  };
  const { moving } = layoutMotion;
  vi.spyOn(layoutMotion, 'moving').mockImplementation((change) => moving(change, provider));
  return {
    get pending() {
      return frames.size;
    },
    advanceTo(elapsed: number) {
      expect(frames.size).toBe(1);
      const [[id, step]] = frames;
      frames.delete(id);
      step(started + elapsed);
    },
  };
}

it.each([
  {
    side: 'left' as const,
    label: 'Resize sidebar',
    paneSelector: '.sidebar',
    minimum: 200,
    collapseAt: 100,
    toClientX: (width: number) => width,
  },
  {
    side: 'right' as const,
    label: 'Resize document pane',
    paneSelector: '.document-pane',
    minimum: 240,
    collapseAt: 140,
    toClientX: (width: number) => 300 + (400 - width),
  },
])('animates the $side pane sliding out when drag-to-hide kicks in', async (spec) => {
  storage.set('river-pilot-left', '300');
  storage.set('river-pilot-right', '400');
  await start();
  const rootEl = app();
  Object.defineProperty(rootEl, 'clientWidth', { value: 1440, configurable: true });
  rootEl.getBoundingClientRect = () => new DOMRect(0, 0, 1440, 800);

  const sidebar = container.querySelector<HTMLElement>('.sidebar')!;
  const doc = container.querySelector<HTMLElement>('.document-pane')!;
  const trackWidth = (side: 'left' | 'right') => {
    const match = rootEl.style.gridTemplateColumns.match(
      side === 'left' ? /^minmax\(\d+px,(\d+(?:\.\d+)?)px\)/ : /minmax\(\d+px,(\d+(?:\.\d+)?)px\)$/,
    );
    return match ? Number(match[1]) : 0;
  };
  sidebar.getBoundingClientRect = () => {
    const w = rootEl.dataset.left === 'hidden' ? 0 : trackWidth('left');
    return new DOMRect(0, 0, w, 800);
  };
  doc.getBoundingClientRect = () => {
    const w = rootEl.dataset.right === 'hidden' ? 0 : trackWidth('right');
    return new DOMRect(1440 - w, 0, w, 800);
  };
  const realComputed = window.getComputedStyle.bind(window);
  vi.spyOn(window, 'getComputedStyle').mockImplementation((element) => {
    const style = realComputed(element);
    if (element === rootEl) {
      return new Proxy(style, {
        get(target, prop) {
          if (prop === 'gridTemplateColumns') {
            const left = rootEl.dataset.left === 'hidden' ? 0 : trackWidth('left');
            const right = rootEl.dataset.right === 'hidden' ? 0 : trackWidth('right');
            const leftSplit = left ? 1 : 0;
            const rightSplit = right ? 1 : 0;
            const middle = 1440 - left - leftSplit - right - rightSplit;
            return `${left}px ${leftSplit}px ${middle}px ${rightSplit}px ${right}px`;
          }
          const value = Reflect.get(target, prop, target);
          return typeof value === 'function' ? value.bind(target) : value;
        },
      });
    }
    return style;
  });

  const slide = trackSlide();
  await startDrag(spec.label);
  await pointer(window, 'pointermove', spec.toClientX(spec.minimum));
  await pointer(window, 'pointermove', spec.toClientX(spec.collapseAt));

  const pane = container.querySelector<HTMLElement>(spec.paneSelector)!;
  expect(shape()[spec.side]).toBe('hidden');
  expect(pane.dataset.sliding).toBe('');
  expect(pane.style.width).toBe(`${spec.minimum}px`);
  const styleRule = [...document.head.querySelectorAll('style')].find((style) =>
    style.textContent?.startsWith('.app { grid-template-columns:'),
  );
  expect(styleRule).toBeDefined();

  // Midpoint of the 260ms slide: the collapsing track is halfway between minimum and 0.
  slide.advanceTo(130);
  expect(styleRule!.textContent).toContain(`${spec.minimum / 2}px`);

  // Advance to the end of the slide animation and verify cleanup.
  slide.advanceTo(260);
  expect(slide.pending).toBe(0);
  expect(pane.dataset.sliding).toBeUndefined();
  expect(pane.style.width).toBe('');
  expect(document.head.querySelectorAll('style')).toHaveLength(0);
});

it('preserves the pointer offset when grabbing a splitter during an opening slide', async () => {
  storage.set('river-pilot-left', '300');
  storage.set('river-pilot-pane-left', 'hidden');
  await start();
  const rootEl = app();
  Object.defineProperty(rootEl, 'clientWidth', { value: 1440, configurable: true });
  rootEl.getBoundingClientRect = () => new DOMRect(0, 0, 1440, 800);

  const sidebar = container.querySelector<HTMLElement>('.sidebar')!;
  const doc = container.querySelector<HTMLElement>('.document-pane')!;
  const splitter = container.querySelector<HTMLElement>('.splitter[aria-label="Resize sidebar"]')!;
  const slidingLeft = () => {
    const rule = [...document.head.querySelectorAll('style')].find((style) =>
      style.textContent?.startsWith('.app { grid-template-columns:'),
    );
    const match = rule?.textContent?.match(/grid-template-columns:\s*(\d+(?:\.\d+)?)px/);
    return match ? Number(match[1]) : undefined;
  };
  const currentLeft = () => {
    if (rootEl.dataset.left === 'hidden') return 0;
    const mid = slidingLeft();
    if (mid !== undefined) return mid;
    const match = rootEl.style.gridTemplateColumns.match(/^minmax\(\d+px,(\d+(?:\.\d+)?)px\)/);
    return match ? Number(match[1]) : 0;
  };
  sidebar.getBoundingClientRect = () => new DOMRect(0, 0, currentLeft(), 800);
  doc.getBoundingClientRect = () => new DOMRect(1020, 0, 420, 800);
  splitter.getBoundingClientRect = () => new DOMRect(currentLeft(), 0, 1, 800);
  const realComputed = window.getComputedStyle.bind(window);
  vi.spyOn(window, 'getComputedStyle').mockImplementation((element) => {
    const style = realComputed(element);
    if (element === rootEl) {
      return new Proxy(style, {
        get(target, prop) {
          if (prop === 'gridTemplateColumns') {
            const left = currentLeft();
            const leftSplit = left ? 1 : 0;
            const middle = 1440 - left - leftSplit - 1 - 420;
            return `${left}px ${leftSplit}px ${middle}px 1px 420px`;
          }
          const value = Reflect.get(target, prop, target);
          return typeof value === 'function' ? value.bind(target) : value;
        },
      });
    }
    return style;
  });

  const slide = trackSlide();
  await point(button('Show left pane'));
  expect(sidebar.dataset.sliding).toBe('');
  // Advance to the midpoint (150px wide) and grab the splitter there.
  slide.advanceTo(130);
  expect(slide.pending).toBe(1);
  expect(splitter.getBoundingClientRect().left).toBe(150);

  splitter.setPointerCapture = () => {};
  splitter.hasPointerCapture = () => false;
  await pointer(splitter, 'pointerdown', 150);
  // Settling snapped the sidebar to 300px and cleared the slide, while keeping cursor-to-splitter alignment.
  expect(sidebar.dataset.sliding).toBeUndefined();
  expect(slide.pending).toBe(0);
  // Dragging to clientX=220 resizes to 220px (not 370px), and dragging to 100px triggers collapse.
  await pointer(window, 'pointermove', 220);
  expect(columns()).toContain('minmax(200px,220px)');
  await pointer(window, 'pointermove', 100);
  expect(shape().left).toBe('hidden');
});

it('ends a pane slide when another thread is chosen, since its pane is a new one', async () => {
  await start();
  if (shape().right === 'shown') await point(button('Hide right pane'));
  const rootEl = app();
  const pane = () => container.querySelector<HTMLElement>('.document-pane')!;
  const width = () => (rootEl.dataset.right === 'hidden' ? 0 : 420);
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
    this: HTMLElement,
  ) {
    return this === pane() ? new DOMRect(1440 - width(), 0, width(), 800) : new DOMRect();
  });
  const realComputed = window.getComputedStyle.bind(window);
  vi.spyOn(window, 'getComputedStyle').mockImplementation((element) =>
    element === rootEl
      ? ({
          gridTemplateColumns: `0px 0px ${1440 - width()}px 0px ${width()}px`,
        } as CSSStyleDeclaration)
      : realComputed(element),
  );

  const slide = trackSlide();
  await point(button('Show right pane'));
  const sliding = pane();
  expect(sliding.dataset.sliding).toBe('');
  expect(slide.pending).toBe(1);

  await choose('other');
  expect(pane()).not.toBe(sliding);
  expect(slide.pending).toBe(0);
  expect(document.head.querySelectorAll('style')).toHaveLength(0);
});

it('clamps a previously saved thin sidebar without hiding it', async () => {
  storage.set('river-pilot-left', '64');
  await start();
  expect(columns()).toContain('minmax(200px,200px)');
  expect(shape().left).toBe('shown');
});

it('clamps a previously saved thin workspace pane without hiding it', async () => {
  storage.set('river-pilot-right', '64');
  await start();
  expect(columns()).toContain('minmax(240px,240px)');
  expect(shape().right).toBe('shown');
});

it('marks the sidebar and document-pane splitters as dragging while resized', async () => {
  await start();
  for (const label of ['Resize sidebar', 'Resize document pane']) {
    const splitter = await startDrag(label);
    expect(splitter.hasAttribute('data-dragging')).toBe(true);
    expect(document.body.classList.contains('resizing')).toBe(true);

    await pointer(window, 'pointerup', 320);
    expect(splitter.hasAttribute('data-dragging')).toBe(false);
    expect(document.body.classList.contains('resizing')).toBe(false);
  }
});
