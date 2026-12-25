// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { RecordPane } from '../src/RecordPane';
import { backendFor } from '../src/StatusBar';
import { NAVIGATION_KEY } from '../src/navigation';
import { OPEN_WORKSPACE_VIEW } from '../src/workspace';
import { hostsSnapshot, setHostsForTest } from '../src/hosts';
import { loadOutbox } from '../src/outbox';
import type { Availability } from '../src/model-availability';
import { SETTLE_MS, rowsStore } from '../src/rows';
import { act as appAction, backend, workflow } from '../src/api';
import { createTranscriptCache, type TranscriptPage } from '../src/transcripts';
import { cachedComposerDraft, type ComposerDraft, seedComposerDraft } from '../src/composerDrafts';
import {
  defaultConfig,
  type Config,
  type Item,
  type NeedsHuman,
  type RuntimeEvent,
  type Thread,
} from '../src/types';

const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
  chatgpt: { status: { signedIn: false, ready: false }, phase: null, error: '', act: vi.fn() },
}));
import { clearDebugErrors, debugErrors } from '../src/report';
import { showToast } from '../src/Toast';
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
vi.mock('../src/windowWatch', () => ({ watchWindowFit: () => () => {} }));
vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('../src/fullScreenPreference', () => ({ applyFullScreenPreference: async () => {} }));
vi.mock('../src/transcripts', async (original) => {
  const module = await original<typeof import('../src/transcripts')>();
  return { ...module, createTranscriptCache: vi.fn(module.createTranscriptCache) };
});
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  saveThread: vi.fn(async () => ({})),
  // First-run setup asks for recent sessions to import; there are none.
  workflow: vi.fn(async (_id: string, kind: string) =>
    kind === 'import_candidates' ? [] : { prs: [] },
  ),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
}));
vi.mock('../src/ThreadHeader', () => ({
  ThreadHeader: () => null,
  useDetails: () => ({ details: undefined, error: '' }),
  prefetchDetails: async () => {},
}));
vi.mock('../src/RecordPane', () => ({ RecordPane: vi.fn(() => null) }));
vi.mock('../src/StatusBar', async (original) => {
  const module = await original<typeof import('../src/StatusBar')>();
  return { ...module, StatusBar: vi.fn(() => null) };
});
// The Settings window covers the app; what it holds is immaterial here.
const settingsConfigs = vi.hoisted(() => [] as Config[]);
vi.mock('../src/Settings', () => ({
  Settings: ({ config, close }: { config: Config; close(): void }) => {
    settingsConfigs.push(config);
    return (
      <div className="settings" role="dialog">
        <button onClick={close}>Done</button>
      </div>
    );
  },
}));
vi.mock('../src/Toast', () => ({ Toast: () => null, showToast: vi.fn() }));
vi.mock('../src/AppliedThemeMode', () => ({ AppliedThemeMode: () => null }));
vi.mock('../src/ChatgptControls', () => ({
  useChatgpt: () => native.chatgpt,
  useSignIn: () => native.chatgpt,
  useChatgptOffered: () => false,
  // The setup wizard's picture of the providers asks which sign-ins this desktop has.
  useDesktopVendorSignIns: () => [],
}));
vi.mock('../src/UpdateControls', () => ({
  useUpdates: () => ({ status: null, open: false }),
  UpdateDialog: () => null,
}));

let container: HTMLDivElement;
let root: Root;
let mounted: boolean;
/** Threads the host made after startup; every later rows read holds them. */
const hosted: Thread[] = [];
const host = (made: Thread) => (hosted.push(made), made);

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((done, failed) => {
    resolve = done;
    reject = failed;
  });
  return { promise, resolve, reject };
}

function thread(id: string, placement: Thread['placement'] = 'active'): Thread {
  return {
    id,
    title: id,
    cwd: '/tmp/project',
    model: '',
    effort: '',
    window: 0,
    contextWindow: null,
    instructions: '',
    placement,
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

function message(id: string, seq: number, text: string): Item {
  return { id, seq, text, threadId: 'selected', kind: 'assistant', state: 'complete' };
}

/** The tables whose rows make a thread used, as the daemon names them (`Store::CLOSABLE_TABLES`). */
const CLOSABLE_TABLES = [
  'items',
  'events',
  'journal',
  'human_decisions',
  'watches',
  'requests',
  'peer_inbox',
  'queued_messages',
  'artifacts',
  'milestones',
  'prs',
  'team_conversations',
  'threads',
];

function startup(providerReady = false) {
  const snapshot = deferred<Record<string, unknown>>();
  const rows = deferred<unknown>();
  const page = deferred<TranscriptPage>();
  let reread: TranscriptPage | undefined;
  native.invoke.mockImplementation((command, args) => {
    if (command === 'snapshot') return snapshot.promise;
    if (command === 'prepare_default_workspace') return Promise.resolve('/tmp/River Pilot');
    if (command === 'rows')
      return rows.promise.then((payload) => {
        const read = payload as { entries: unknown[]; through: number };
        const made = hosted.map((t) => rowEntry('threads', t.id, t.id, { id: t.id, body: t }));
        return { ...read, entries: [...read.entries, ...made] };
      });
    if (command === 'views') return Promise.resolve({ outstandingRequests: [], closable: [] });
    if (command === 'tail_from') return Promise.resolve();
    if (command === 'transcript_page') {
      if (args?.threadId === 'selected') return reread ? Promise.resolve(reread) : page.promise;
      return Promise.resolve({ threadId: args?.threadId, items: [], before: null });
    }
    if (command === 'compose_save_draft' || command === 'compose_send')
      return Promise.resolve(true);
    if (command === 'sign_in_status') return Promise.resolve({ ready: true });
    if (command === 'frontend_loaded') return Promise.resolve();
    if (command === 'backend' && args?.method === 'hosts')
      return Promise.resolve({
        self: { id: 'self', name: 'ada-mbp' },
        hosts: [],
        config: { defaultHost: '', hosts: [] },
      });
    if (command === 'attach_sync_progress' || command === 'attach_badge') return Promise.resolve();
    if (command === 'set_menu_keys') return Promise.resolve();
    if (command === 'set_thread_menu') return Promise.resolve();
    if (command === 'set_tray_state') return Promise.resolve();
    if (command === 'page_preview_delete_thread') return Promise.resolve();
    // The app keeps no off of usage analytics that waits for its daemon.
    if (command === 'usage_state')
      return Promise.resolve({ epoch: 1, reporting: false, pending: false, host: '' });
    if (command === 'backend' && args?.method === 'welcome_connectivity')
      return providerReady
        ? Promise.resolve({ provider: 'openai', model: 'fixture' })
        : Promise.reject(new Error('OpenAI gateway unreachable'));
    if (command === 'backend' && args?.method === 'dismiss_welcome') return Promise.resolve();
    throw new Error(`Unexpected IPC command: ${command}`);
  });
  const complete = (
    welcome = { threadId: null as string | null, dismissed: true },
    defaultWorkspace = '/tmp/project',
    threads = [thread('selected'), thread('other'), thread('retired', 'retired')],
    warps: { id: string; name: string; color: number }[] = [],
    /** `null`: a daemon from before the list, which sends none. */
    closableTables: string[] | null = CLOSABLE_TABLES,
    configPatch: Partial<Config> = {},
  ) => {
    rows.resolve({
      entries: [
        ...threads.map((t) => rowEntry('threads', t.id, t.id, { id: t.id, body: t })),
        ...warps.map((warp) => rowEntry('warps', warp.id, '', { id: warp.id, body: warp })),
      ],
      through: 1,
    });
    snapshot.resolve({
      warps: [],
      welcome,
      config: { ...defaultConfig, defaultWorkspace, ...configPatch },
      configPath: '/tmp/config.toml',
      home: '/tmp',
      project: null,
      launchThreads: null,
      error: null,
      closableTables: closableTables ?? undefined,
    });
  };
  /** What a page read after the bootstrap's cursor holds. */
  const serve = (latest: TranscriptPage) => {
    reread = latest;
  };
  return { snapshot, rows, page, complete, serve };
}

function cache() {
  return vi.mocked(createTranscriptCache).mock.results[0].value as ReturnType<
    typeof createTranscriptCache
  >;
}

function requestedThreads() {
  return native.invoke.mock.calls
    .filter(([command]) => command === 'transcript_page')
    .map(([, args]) => args?.threadId);
}

let seq = 1;
function rowEntry(tbl: string, key: string, thread: string, row: Record<string, unknown>) {
  return { tbl, key, thread, seq, row };
}

/** What the daemon's change log delivers for a runtime change. */
function emit(event: RuntimeEvent) {
  const listener = native.listeners.get('river-pilot-rows');
  expect(listener).toBeDefined();
  seq += 1;
  const entry = event.item
    ? rowEntry('items', JSON.stringify([event.threadId, event.item.id]), event.threadId, {
        thread_id: event.threadId,
        id: event.item.id,
        seq: event.item.seq ?? seq,
        body: event.item,
      })
    : event.thread
      ? rowEntry('threads', event.threadId, event.threadId, {
          id: event.threadId,
          body: event.thread,
        })
      : rowEntry('events', String(seq), event.threadId, { body: event });
  listener!({ payload: { entries: [entry], through: seq } });
  return new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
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
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  mounted = true;
});

afterEach(async () => {
  if (mounted) await act(async () => root.unmount());
  container.remove();
  native.listeners.clear();
  hosted.length = 0;
  native.chatgpt.status = { signedIn: false, ready: false };
  vi.mocked(backend).mockImplementation(async () => ({ docs: [], skills: [], invalidSkills: [] }));
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it('never mounts welcome in a selected thread with unfinished setup', async () => {
  const pending = startup();
  await act(async () => {
    root.render(<App />);
  });
  await act(async () => {
    pending.page.resolve({
      threadId: 'selected',
      items: [message('reply', 1, 'Working reply')],
      before: null,
    });
    pending.complete({ threadId: 'selected', dismissed: false });
  });
  expect(container.querySelector('.messages')?.textContent).toContain('Working reply');
  expect(container.querySelector('.welcome-setup')).toBeNull();
  expect(native.invoke.mock.calls.some(([, args]) => args?.method === 'welcome_connectivity')).toBe(
    false,
  );
});

it('offers starters in a thread with no messages until its first one arrives', async () => {
  const pending = startup();
  await act(async () => root.render(<App />));
  expect(container.querySelector('.thread-starters')).toBeNull();
  await act(async () => {
    pending.page.resolve({ threadId: 'selected', items: [], before: null });
    pending.complete();
  });
  expect(container.querySelectorAll('.thread-starters button')).toHaveLength(3);
  await act(async () =>
    emit({ kind: 'item', threadId: 'selected', item: message('reply', 2, 'Working reply') }),
  );
  expect(container.querySelector('.thread-starters')).toBeNull();
});

it('shows first-run welcome as a full pane without selecting its old thread', async () => {
  localStorage.removeItem('river-pilot-selected');
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () =>
    pending.complete({ threadId: 'selected', dismissed: false }, '/tmp/project', [
      thread('selected'),
    ]),
  );
  expect(container.querySelector('main > .welcome-setup')).not.toBeNull();
  expect(container.querySelector('.messages')).toBeNull();
  expect(container.querySelector('textarea[aria-label="Message"]')).toBeNull();
  expect(container.textContent).toContain('Use your own providers');
  // The wizard fills the window: no thread list, and no way to show one.
  expect(container.querySelector('.app')!.getAttribute('data-left')).toBe('hidden');
  expect(container.querySelector('.pane-toggle[aria-label$="left pane"]')).toBeNull();
});

it('shows the thread list during unfinished setup once real threads exist', async () => {
  localStorage.removeItem('river-pilot-selected');
  const pending = startup();
  await act(async () => root.render(<App />));
  // With only the hidden legacy welcome thread, the sidebar stays hidden.
  await act(async () =>
    pending.complete({ threadId: 'selected', dismissed: false }, '/tmp/project', [
      thread('selected'),
    ]),
  );
  expect(container.querySelector('.app')!.getAttribute('data-left')).toBe('hidden');
  expect(container.querySelector('.pane-toggle[aria-label$="left pane"]')).toBeNull();

  // Once a real thread arrives (e.g. created on disk or synced from a peer), the sidebar appears.
  const arrived = thread('setup-real-thread');
  await act(async () => emit({ kind: 'thread', threadId: arrived.id, thread: arrived }));
  expect(container.querySelector('.app')!.getAttribute('data-left')).toBe('shown');
  expect(container.querySelector('[data-thread="setup-real-thread"]')).not.toBeNull();
  expect(container.querySelector('.pane-toggle[aria-label$="left pane"]')).not.toBeNull();

  // Deleting the last real thread hides the sidebar again while setup is still open.
  await act(async () =>
    emit({ kind: 'thread', threadId: arrived.id, thread: { ...arrived, deleted: true } }),
  );
  expect(container.querySelector('.app')!.getAttribute('data-left')).toBe('hidden');
});

it('hides empty sidebar sections on the appearance step and restores them when a thread arrives', async ({
  onTestFinished,
}) => {
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/firstrun.css`, 'utf8');
  document.head.append(style);
  onTestFinished(() => style.remove());
  localStorage.removeItem('river-pilot-selected');
  const pending = startup();
  await act(async () => root.render(<App />));
  // With the Needs you tab shown, its switch hides and returns with the list.
  await act(async () =>
    pending.complete(
      { threadId: null, dismissed: false },
      '/tmp/project',
      [],
      [],
      CLOSABLE_TABLES,
      {
        sidebarTabs: { needsYou: true },
      },
    ),
  );
  const visibility = (selector: string) =>
    getComputedStyle(container.querySelector(selector)!).visibility;
  const shown = (state: string) => {
    expect(visibility('nav[aria-label="Threads"]')).toBe(state);
    expect(visibility('.sidebar-focus')).toBe(state);
  };
  shown('hidden');
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.welcome-setup .row .link')!.click(),
  );
  expect(container.querySelector('[aria-label="Appearance setup"]')).not.toBeNull();
  expect(visibility('.sidebar-top')).toBe('visible');
  shown('hidden');
  const arrived = thread('real-thread');
  await act(async () => emit({ kind: 'thread', threadId: arrived.id, thread: arrived }));
  shown('visible');
  expect(visibility('[data-thread="real-thread"]')).toBe('visible');
});

it('goes back through setup’s steps from the window’s own Back', async () => {
  localStorage.removeItem('river-pilot-selected');
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete({ threadId: 'selected', dismissed: false }));
  const step = () => container.querySelector('.setup-trail [aria-current="step"]')!.textContent;
  const titleButton = (label: string) =>
    container.querySelector<HTMLButtonElement>(`.title-bar button[aria-label="${label}"]`)!;
  expect(step()).toBe('Connect');
  // The steps have no button of their own, and there is nothing to go forward to.
  expect(container.querySelector('.setup-nav button')).toBeNull();
  expect(titleButton('Back').disabled).toBe(true);
  expect(titleButton('Forward').disabled).toBe(true);
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.welcome-setup .row .link')!.click(),
  );
  expect(step()).toBe('Appearance');
  expect(titleButton('Back').disabled).toBe(false);
  await act(async () => titleButton('Back').click());
  expect(step()).toBe('Connect');
  expect(native.invoke.mock.calls.some(([name]) => name === 'prepare_default_workspace')).toBe(
    false,
  );
  // The first step has no way back.
  expect(titleButton('Back').disabled).toBe(true);
});

it('starts at Connect and waits for the automatic workspace before leaving Appearance', async () => {
  localStorage.removeItem('river-pilot-selected');
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete({ threadId: null, dismissed: false }, '', []));
  expect(container.querySelector('[aria-current="step"]')?.textContent).toBe('Connect');
  expect(container.querySelector('.status-dock')).toBeNull();
  expect(vi.mocked(RecordPane).mock.lastCall?.[0].actionsTarget).toBeNull();
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.welcome-setup .row .link')!.click(),
  );
  expect(container.querySelector('.working-folder')).toBeNull();
  expect(workflow).not.toHaveBeenCalledWith('', 'import_candidates', {});
  const folder = '/tmp/River Pilot';
  expect(appAction).toHaveBeenCalledWith({
    action: 'set_config',
    patch: { defaultWorkspace: folder },
  });
  const next = container.querySelector<HTMLButtonElement>('.setup-appearance button.primary')!;
  expect(next.disabled).toBe(true);
  await act(async () =>
    native.listeners.get('river-pilot-config')!({
      payload: { ...defaultConfig, defaultWorkspace: folder },
    }),
  );
  expect(next.disabled).toBe(false);
  expect(container.querySelector('.status-dock')).toBeNull();
  expect(vi.mocked(RecordPane).mock.lastCall?.[0].actionsTarget).toBeNull();
  await act(async () => next.click());
  expect(container.querySelector('.first-run')).toBeNull();
  expect(container.querySelector('.status-dock')).not.toBeNull();
  expect(vi.mocked(RecordPane).mock.lastCall?.[0].actionsTarget).toBe(
    container.querySelector('.title-thread-actions'),
  );
});

it('offers the folder picker only if automatic creation fails', async () => {
  localStorage.removeItem('river-pilot-selected');
  const pending = startup();
  const invoke = native.invoke.getMockImplementation()!;
  native.invoke.mockImplementation((name, args) =>
    name === 'prepare_default_workspace'
      ? Promise.reject(new Error('permission denied'))
      : invoke(name, args),
  );
  await act(async () => root.render(<App />));
  await act(async () => pending.complete({ threadId: null, dismissed: false }, '', []));
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.welcome-setup .row .link')!.click(),
  );
  expect(container.querySelector('.setup-appearance .working-folder button')).not.toBeNull();
  expect(container.querySelector('.setup-appearance button.primary')).toBeNull();
});

it.each([false, true])(
  'checks the runtime provider path before the first-thread setup step (providerReady=%s)',
  async (providerReady) => {
    localStorage.removeItem('river-pilot-selected');
    const pending = startup(providerReady);
    await act(async () => root.render(<App />));
    await act(async () => pending.complete({ threadId: 'selected', dismissed: false }));
    if (providerReady) {
      expect(container.querySelector('[aria-current="step"]')?.textContent).toBe('Appearance');
      await act(async () =>
        container.querySelector<HTMLButtonElement>('.setup-appearance button.primary')!.click(),
      );
    }
    expect(container.querySelector('.welcome-setup')).not.toBeNull();
    expect(container.textContent).toContain(
      providerReady ? 'You’re ready' : 'Use your own providers',
    );
    expect(
      native.invoke.mock.calls.some(([, args]) => args?.method === 'welcome_connectivity'),
    ).toBe(true);
    expect(native.invoke.mock.calls.some(([, args]) => args?.method === 'dismiss_welcome')).toBe(
      false,
    );
  },
);

it.each(['before', 'after'] as const)(
  'clears unfinished setup on a successful provider response %s the snapshot arrives',
  async (timing) => {
    localStorage.removeItem('river-pilot-selected');
    const pending = startup();
    await act(async () => root.render(<App />));
    if (timing === 'after') {
      await act(async () => pending.complete({ threadId: 'selected', dismissed: false }));
      await act(async () => emit({ kind: 'usage', threadId: 'selected', estimated: true }));
      expect(container.querySelector('.welcome-setup')).not.toBeNull();
    }
    await act(async () => emit({ kind: 'usage', threadId: 'selected', estimated: false }));
    if (timing === 'before')
      await act(async () => pending.complete({ threadId: 'selected', dismissed: false }));
    expect(container.querySelector('.welcome-setup')).toBeNull();
  },
);

it.each([
  ['selected', 'selected'],
  [null, 'other'],
] as const)(
  'creates a new thread in a known project without the dialog when no default workspace is set (selected=%s)',
  async (selected, source) => {
    if (selected) localStorage.setItem('river-pilot-selected', selected);
    else localStorage.removeItem('river-pilot-selected');
    vi.mocked(workflow).mockImplementation(async (id: string, kind: string) =>
      kind === 'create'
        ? host({ ...thread(id), title: 'New thread' })
        : kind === 'import_candidates'
          ? []
          : { prs: [] },
    );
    const pending = startup();
    await act(async () => root.render(<App />));
    await act(async () => pending.complete(undefined, ''));
    await act(async () =>
      emit({
        kind: 'thread',
        threadId: 'other',
        thread: { ...thread('other'), lastUsedAt: '2026-11-02T00:00:00Z' },
      }),
    );
    const fileAction = native.listeners.get('river-pilot-file-action');
    expect(fileAction).toBeDefined();
    await act(async () => fileAction!({ payload: 'new-thread' }));
    expect(document.querySelector('[aria-label="Cancel new thread"]')).toBeNull();
    expect(workflow).toHaveBeenCalledWith(
      expect.any(String),
      'create',
      expect.objectContaining({
        projectOf: source,
        fromThread: undefined,
        cwd: undefined,
        warp: undefined,
      }),
    );
  },
);

function refusingInferredProject() {
  vi.mocked(workflow).mockImplementation(async (_id: string, kind: string) => {
    if (kind === 'create') throw new Error('opening workspace /tmp/project');
    if (kind === 'projects' || kind === 'worktrees' || kind === 'import_candidates') return [];
    return { prs: [] };
  });
}

it('keeps a new thread opened at once in its composer, without the dialog, when the host refuses the inferred project', async () => {
  refusingInferredProject();
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete(undefined, ''));
  await act(async () =>
    native.listeners.get('river-pilot-file-action')!({ payload: 'new-thread' }),
  );
  expect(workflow).toHaveBeenCalledWith(
    expect.any(String),
    'create',
    expect.objectContaining({ projectOf: 'selected' }),
  );
  // No dialog covers the composer the user is in; it says why instead.
  expect(document.querySelector('[aria-label="Cancel new thread"]')).toBeNull();
  expect(container.querySelector('.composer-error')?.textContent).toContain(
    'opening workspace /tmp/project',
  );
});

it('opens the new thread dialog when the host refuses the project a started thread inferred', async () => {
  refusingInferredProject();
  localStorage.removeItem('river-pilot-selected');
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete(undefined, ''));
  await act(async () =>
    emit({
      kind: 'thread',
      threadId: 'other',
      thread: { ...thread('other'), lastUsedAt: '2026-11-02T00:00:00Z' },
    }),
  );
  // The new-thread box opens its thread only once the host has it.
  const box = container.querySelector<HTMLTextAreaElement>(
    'form[aria-label="New thread"] textarea',
  )!;
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  await act(async () => {
    setter.call(box, 'Run the rig');
    box.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => {
    box.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
  });
  expect(workflow).toHaveBeenCalledWith(
    expect.any(String),
    'create',
    expect.objectContaining({ projectOf: 'other' }),
  );
  expect(document.querySelector('[aria-label="Cancel new thread"]')).not.toBeNull();
  expect(box.value).toBe('Run the rig');
});

function pressNewThread(shift = false) {
  const press = new KeyboardEvent('keydown', {
    key: shift ? 'N' : 'n',
    code: 'KeyN',
    metaKey: true,
    shiftKey: shift,
    bubbles: true,
    cancelable: true,
  });
  window.dispatchEvent(press);
  return press;
}

function createsOf() {
  return vi.mocked(workflow).mock.calls.filter(([, kind]) => kind === 'create');
}

function creatingQuietly() {
  vi.mocked(workflow).mockImplementation(async (id: string, kind: string) => {
    if (kind === 'projects' || kind === 'worktrees' || kind === 'import_candidates') return [];
    if (kind === 'create') return host({ ...thread(id), title: 'New thread' });
    if (kind === 'project_root') throw new Error('not a project');
    return { prs: [] };
  });
}

it('holds a quick new thread asked for before startup loaded, then makes it in the default workspace', async () => {
  creatingQuietly();
  const pending = startup();
  await act(async () => root.render(<App />));
  const press = pressNewThread();
  await act(async () => {});
  expect(press.defaultPrevented).toBe(true);
  // Without the snapshot the window knows no default workspace yet: it must
  // not decide, so neither a thread nor the folder dialog appears.
  expect(createsOf()).toHaveLength(0);
  expect(document.querySelector('[aria-label="Cancel new thread"]')).toBeNull();
  // It says so at once; the status bar it points at is stubbed out here.
  expect(vi.mocked(showToast).mock.calls.map(([text]) => text)).toContain(
    'Opening a new thread once River Pilot has loaded',
  );
  await act(async () =>
    native.listeners.get('river-pilot-file-action')!({ payload: 'new-thread' }),
  );
  expect(createsOf()).toHaveLength(0);
  await act(async () => pending.complete());
  expect(createsOf()).toHaveLength(1);
  expect(createsOf()[0][2]).toEqual(expect.objectContaining({ cwd: '/tmp/project' }));
  expect(document.querySelector('[aria-label="Cancel new thread"]')).toBeNull();
});

it('waits for the saved model after a failed startup read instead of using the window defaults', async () => {
  creatingQuietly();
  const pending = startup();
  await act(async () => root.render(<App />));
  pressNewThread();
  const recovered = startup();
  await act(async () => pending.snapshot.reject(new Error('fixture bootstrap read failed')));
  expect(createsOf()).toHaveLength(0);
  expect(document.querySelector('[aria-label="Cancel new thread"]')).toBeNull();

  const defaultModel = 'hosted/vendor/model-1';
  await act(async () => {
    recovered.complete(undefined, undefined, [], [], undefined, { defaultModel });
  });
  expect(createsOf()).toHaveLength(1);
  expect(createsOf()[0][2]).toMatchObject({ model: defaultModel });
});

it('opens the folder dialog for a held quick new thread when startup brings no workspace', async () => {
  creatingQuietly();
  const pending = startup();
  await act(async () => root.render(<App />));
  pressNewThread();
  await act(async () => {});
  expect(document.querySelector('[aria-label="Cancel new thread"]')).toBeNull();
  // No default workspace and no thread to take a project from.
  await act(async () => pending.complete(undefined, '', [thread('retired', 'retired')]));
  expect(createsOf()).toHaveLength(0);
  expect(document.querySelector('[aria-label="Cancel new thread"]')).not.toBeNull();
});

function pressChief() {
  const press = new KeyboardEvent('keydown', {
    key: 'c',
    code: 'KeyC',
    metaKey: true,
    shiftKey: true,
    bubbles: true,
    cancelable: true,
  });
  window.dispatchEvent(press);
  return press;
}

it('holds the Chief of Staff asked for before startup loaded, then opens the one startup brings', async () => {
  creatingQuietly();
  host({ ...thread('chief'), title: 'Chief of Staff', delegate: true });
  localStorage.setItem('river-pilot-selected', 'other');
  const pending = startup();
  await act(async () => root.render(<App />));
  const press = pressChief();
  await act(async () => {});
  expect(press.defaultPrevented).toBe(true);
  // Which thread is the Chief of Staff, if any, is not known yet: it must not
  // start a new one, and neither a thread nor the folder dialog appears.
  expect(createsOf()).toHaveLength(0);
  expect(document.querySelector('[aria-label="Cancel new thread"]')).toBeNull();
  expect(vi.mocked(showToast).mock.calls.map(([text]) => text)).toContain(
    'Opening the Chief of Staff once River Pilot has loaded',
  );
  await act(async () =>
    pending.complete(undefined, undefined, [
      thread('other'),
      { ...thread('chief'), title: 'Chief of Staff', delegate: true },
    ]),
  );
  expect(createsOf()).toHaveLength(0);
  expect(document.querySelector('[aria-label="Cancel new thread"]')).toBeNull();
  expect(
    container.querySelector('.sidebar-actions .chief-icon > button')!.getAttribute('aria-current'),
  ).toBe('page');
});

it('sets up a Chief of Staff asked for before startup loaded once startup brings none', async () => {
  creatingQuietly();
  const pending = startup();
  await act(async () => root.render(<App />));
  pressChief();
  await act(async () => {});
  expect(createsOf()).toHaveLength(0);
  await act(async () => pending.complete());
  expect(createsOf()).toHaveLength(1);
  expect(createsOf()[0][2]).toEqual(expect.objectContaining({ cwd: '/tmp/project' }));
});

it('keeps the Chief of Staff asked for before a failed startup until the threads are read', async () => {
  creatingQuietly();
  localStorage.setItem('river-pilot-selected', 'other');
  const pending = startup();
  await act(async () => root.render(<App />));
  pressChief();
  await act(async () => {});
  // The config can arrive on its own before the read fails: a default workspace is no reason to
  // start a Chief of Staff the window cannot yet tell is missing.
  await act(async () =>
    native.listeners.get('river-pilot-config')!({
      payload: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
    }),
  );
  await act(async () => pending.snapshot.reject(new Error('fixture bootstrap read failed')));
  expect(createsOf()).toHaveLength(0);
  expect(document.querySelector('[aria-label="Cancel new thread"]')).toBeNull();
  // The link comes back, and a bootstrap reads the threads: the Chief of Staff they hold opens.
  const failed = native.invoke.getMockImplementation()!;
  native.invoke.mockImplementation((command, args) =>
    command === 'snapshot'
      ? Promise.resolve({
          warps: [],
          welcome: { threadId: null, dismissed: true },
          config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
          configPath: '/tmp/config.toml',
          home: '/tmp',
          project: null,
          launchThreads: null,
          error: null,
        })
      : failed(command, args),
  );
  await act(async () => {
    pending.complete(undefined, undefined, [
      thread('other'),
      { ...thread('chief'), title: 'Chief of Staff', delegate: true },
    ]);
    native.listeners.get('river-pilot-resync')!({ payload: null });
  });
  expect(createsOf()).toHaveLength(0);
  expect(
    container.querySelector('.sidebar-actions .chief-icon > button')!.getAttribute('aria-current'),
  ).toBe('page');
});

it('offers no Chief of Staff after a failed startup, and holds its icon, until the threads are read', async () => {
  creatingQuietly();
  localStorage.setItem('river-pilot-selected', 'other');
  const pending = startup();
  await act(async () => root.render(<App />));
  // The config arrives on its own, then the read fails: the window shows its icon, though it
  // cannot yet tell whether a Chief of Staff exists, so it does not offer one.
  await act(async () =>
    native.listeners.get('river-pilot-config')!({
      payload: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
    }),
  );
  await act(async () => pending.snapshot.reject(new Error('fixture bootstrap read failed')));
  expect(document.querySelector('.chief-hint')).toBeNull();
  const icon = container.querySelector<HTMLButtonElement>('.sidebar-actions .chief-icon > button')!;
  await act(async () => icon.click());
  expect(createsOf()).toHaveLength(0);
  // A bootstrap that reads the threads finds one: it opens, and none is started.
  const failed = native.invoke.getMockImplementation()!;
  native.invoke.mockImplementation((command, args) =>
    command === 'snapshot'
      ? Promise.resolve({
          warps: [],
          welcome: { threadId: null, dismissed: true },
          config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
          configPath: '/tmp/config.toml',
          home: '/tmp',
          project: null,
          launchThreads: null,
          error: null,
        })
      : failed(command, args),
  );
  await act(async () => {
    pending.complete(undefined, undefined, [
      thread('other'),
      { ...thread('chief'), title: 'Chief of Staff', delegate: true },
    ]);
    native.listeners.get('river-pilot-resync')!({ payload: null });
  });
  expect(createsOf()).toHaveLength(0);
  expect(
    container.querySelector('.sidebar-actions .chief-icon > button')!.getAttribute('aria-current'),
  ).toBe('page');
});

it('leaves a decision new while Settings covers the thread that asks it', async () => {
  const chief = { ...thread('chief'), title: 'Chief of Staff', delegate: true };
  host(chief);
  localStorage.setItem('river-pilot-selected', 'chief');
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete(undefined, undefined, [thread('other'), chief]));
  await act(async () => window.dispatchEvent(new Event('focus')));
  const seen = () => JSON.parse(localStorage.getItem('river-pilot-seen-needs') ?? '[]') as string[];
  const decision = {
    id: 'release',
    kind: 'decision',
    declaredKind: 'decision',
    dismissed: false,
    version: 'v1',
    title: 'Release channel',
    url: 'thread:chief',
    threadId: 'chief',
    threadTitle: 'Chief of Staff',
    since: '2026-11-24T08:00:00Z',
    priority: 'p2',
  } as NeedsHuman;
  await act(async () => native.listeners.get('river-pilot-open-settings')!({ payload: null }));
  expect(document.querySelector('.settings')).not.toBeNull();
  await act(async () => native.listeners.get('river-pilot-needs-human')!({ payload: [decision] }));
  // Settings covers the thread: the decision arrived where the user cannot see it.
  expect(seen()).toEqual([]);
  expect(container.querySelector('.sidebar-actions .chief-icon .chief-new')).not.toBeNull();
  await act(async () => document.querySelector<HTMLButtonElement>('.settings button')!.click());
  expect(document.querySelector('.settings')).toBeNull();
  // Back in the thread, it shows, and is seen.
  expect(seen()).toEqual(['release@v1']);
});

it('acts on other shortcuts during startup rather than holding them', async () => {
  creatingQuietly();
  const pending = startup();
  await act(async () => root.render(<App />));
  pressNewThread(true);
  await act(async () => {});
  expect(document.querySelector('[aria-label="Cancel new thread"]')).not.toBeNull();
  await act(async () => pending.complete());
  expect(createsOf()).toHaveLength(0);
});

function withPeer(
  closable: () => string[],
  save: (threadId: string) => Promise<boolean> = async () => true,
) {
  const base = native.invoke.getMockImplementation()!;
  native.invoke.mockImplementation((command, args) =>
    command === 'views'
      ? Promise.resolve({ outstandingRequests: [], closable: closable() })
      : command === 'compose_save_draft'
        ? save((args?.draft as { threadId: string }).threadId)
        : base(command, args),
  );
  vi.mocked(backend).mockImplementation(async (method: string) =>
    method === 'hosts'
      ? {
          self: { id: 'self', name: 'ada-mbp' },
          hosts: [{ id: 'vm', name: 'vm-ada', state: 'connected', rttMs: 70, synced: true }],
          config: {
            defaultHost: '',
            hosts: [{ name: 'vm-ada', workspace: '/home/ada', command: [] }],
          },
        }
      : { docs: [], skills: [], invalidSkills: [] },
  );
}

async function pickHost(name: string) {
  const chip = container.querySelector<HTMLButtonElement>('button[aria-label="Host"]')!;
  await act(async () => chip.click());
  const item = container.querySelector<HTMLButtonElement>(
    `[role="menuitemradio"][data-host="${name}"]`,
  )!;
  await act(async () => item.click());
}

it('moves an unused new thread to the host picked in its composer, without the New Thread dialog', async () => {
  const created: string[] = [];
  vi.mocked(workflow).mockImplementation(async (id: string, kind: string) => {
    if (kind === 'projects' || kind === 'worktrees' || kind === 'import_candidates') return [];
    if (kind !== 'create') return { prs: [] };
    created.push(id);
    return host({ ...thread(id), title: 'New thread' });
  });
  const pending = startup();
  withPeer(() => created);
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  await act(async () =>
    native.listeners.get('river-pilot-file-action')!({ payload: 'new-thread' }),
  );
  expect(created).toHaveLength(1);
  await pickHost('vm-ada');
  expect(document.querySelector('[aria-label="Cancel new thread"]')).toBeNull();
  expect(container.querySelector('[role="menu"][aria-label="Run on"]')).toBeNull();
  const creates = vi.mocked(workflow).mock.calls.filter(([, kind]) => kind === 'create');
  expect(creates.at(-1)).toEqual([
    created[1],
    'create',
    expect.objectContaining({ host: 'vm-ada' }),
  ]);
  expect(appAction).toHaveBeenCalledWith({ action: 'close_thread', id: created[0] });
});

async function newThreadOnPeerPick(
  draft?: ComposerDraft,
  save?: (threadId: string, created: string[]) => Promise<boolean>,
) {
  const created: string[] = [];
  vi.mocked(workflow).mockImplementation(async (id: string, kind: string) => {
    if (kind === 'projects' || kind === 'worktrees' || kind === 'import_candidates') return [];
    if (kind !== 'create') return { prs: [] };
    created.push(id);
    return host({ ...thread(id), title: 'New thread', contextWindow: null, window: 400_000 });
  });
  const pending = startup();
  withPeer(() => created, save ? (threadId) => save(threadId, created) : undefined);
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  await act(async () =>
    native.listeners.get('river-pilot-file-action')!({ payload: 'new-thread' }),
  );
  if (draft) await act(async () => seedComposerDraft(created[0], draft));
  await pickHost('vm-ada');
  return created;
}

it('carries a typed draft to the picked host, saved there before the first thread closes', async () => {
  const created = await newThreadOnPeerPick({ text: 'Run the rig', attachments: [] });
  expect(created).toHaveLength(2);
  expect(workflow).toHaveBeenCalledWith(
    created[1],
    'create',
    expect.objectContaining({ host: 'vm-ada', contextWindow: 400_000 }),
  );
  expect(cachedComposerDraft(created[1])?.text).toBe('Run the rig');
  const saved = native.invoke.mock.calls.findIndex(
    ([command, args]) =>
      command === 'compose_save_draft' &&
      (args?.draft as { threadId: string }).threadId === created[1],
  );
  expect(saved).toBeGreaterThanOrEqual(0);
  const closed = vi
    .mocked(appAction)
    .mock.calls.findIndex(
      ([action]) =>
        action.action === 'close_thread' && (action as { id: string }).id === created[0],
    );
  expect(closed).toBeGreaterThanOrEqual(0);
  expect(native.invoke.mock.invocationCallOrder[saved]).toBeLessThan(
    vi.mocked(appAction).mock.invocationCallOrder[closed],
  );
});

it('keeps the first thread and its draft when the draft cannot be saved on the new one', async () => {
  const created = await newThreadOnPeerPick(
    { text: 'Run the rig', attachments: [] },
    async (threadId, created) => {
      if (threadId === created[1]) throw new Error('disk full');
      return true;
    },
  );
  expect(created).toHaveLength(2);
  expect(cachedComposerDraft(created[0])?.text).toBe('Run the rig');
  expect(appAction).not.toHaveBeenCalledWith(expect.objectContaining({ action: 'close_thread' }));
});

it('opens New Thread instead of moving a draft that holds attachments', async () => {
  const created = await newThreadOnPeerPick({
    text: '',
    attachments: [{ path: '/tmp/shot.png', name: 'shot.png', mediaType: 'image/png' }],
  });
  expect(created).toHaveLength(1);
  expect(document.querySelector('[aria-label="Cancel new thread"]')).not.toBeNull();
  expect(appAction).not.toHaveBeenCalledWith(expect.objectContaining({ action: 'close_thread' }));
});

it('opens New Thread on the picked host for a thread that is already in use', async () => {
  vi.mocked(workflow).mockImplementation(async (_id: string, kind: string) =>
    kind === 'projects' || kind === 'worktrees' || kind === 'import_candidates' ? [] : { prs: [] },
  );
  const pending = startup();
  withPeer(() => []);
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  await pickHost('vm-ada');
  expect(document.querySelector('[aria-label="Cancel new thread"]')).not.toBeNull();
  expect(workflow).not.toHaveBeenCalledWith(expect.any(String), 'create', expect.anything());
  expect(appAction).not.toHaveBeenCalledWith(expect.objectContaining({ action: 'close_thread' }));
});

it('marks startup ready only after persisted settings load', async () => {
  const pending = startup();
  const marks = () => performance.getEntriesByName('river-pilot-startup-committed').length;
  const baseline = marks();
  await act(async () => root.render(<App />));
  expect(marks()).toBe(baseline);
  expect(native.invoke.mock.calls.some(([command]) => command === 'snapshot')).toBe(true);

  await act(async () => pending.complete());
  expect(marks()).toBe(baseline + 1);
  expect(native.invoke.mock.calls.some(([command]) => command === 'frontend_loaded')).toBe(true);
});

it('restores workspace history only after its thread metadata is available', async () => {
  sessionStorage.setItem(
    NAVIGATION_KEY,
    JSON.stringify({
      back: [],
      current: {
        location: {
          thread: 'selected',
          document: {
            id: 'plan:restored',
            kind: 'plan',
            threadId: 'selected',
            artifactId: 'restored',
          },
        },
      },
      forward: [],
    }),
  );
  const pending = startup();
  await act(async () => root.render(<App />));
  expect(RecordPane).not.toHaveBeenCalled();
  await act(async () => pending.complete());
  expect(RecordPane).toHaveBeenCalled();
  expect(vi.mocked(RecordPane).mock.calls.every(([props]) => props.thread?.id === 'selected')).toBe(
    true,
  );
});

it.each(['before', 'after'] as const)(
  'starts only the selected transcript before snapshot and merges startup events when its page arrives %s metadata',
  async (pageTiming) => {
    const pending = startup();
    await act(async () => root.render(<App />));
    const commands = native.invoke.mock.calls.map(([command]) => command);
    expect(commands.indexOf('transcript_page')).toBeGreaterThanOrEqual(0);
    expect(commands.indexOf('transcript_page')).toBeLessThan(commands.indexOf('snapshot'));
    expect(requestedThreads()).toEqual(['selected']);
    expect(container.querySelector('.message.assistant')).toBeNull();

    const streamed = message('streamed', 2, 'Completed while metadata was loading');
    await act(async () => {
      emit({ kind: 'item', threadId: 'selected', item: streamed });
      emit({ kind: 'item', threadId: 'other', item: { ...streamed, threadId: 'other' } });
      emit({ kind: 'item', threadId: 'retired', item: { ...streamed, threadId: 'retired' } });
    });
    // Rows wait for the first page, which places them against its own range.
    expect(cache().get('selected').items).toEqual([]);
    expect(cache().get('other').items).toEqual([]);
    expect(cache().get('retired').items).toEqual([]);

    const completePage = () =>
      pending.page.resolve({
        threadId: 'selected',
        items: [
          message('old', 1, 'Persisted history'),
          { ...streamed, text: 'Stale partial response', state: 'running' },
        ],
        before: null,
      });
    if (pageTiming === 'before') {
      await act(async () => completePage());
      expect(cache().get('selected').loaded).toBe(true);
      expect(container.querySelector('.message.assistant')).toBeNull();
    }
    pending.serve({
      threadId: 'selected',
      items: [message('old', 1, 'Persisted history'), streamed],
      before: null,
    });
    await act(async () => pending.complete());
    if (pageTiming === 'after') await act(async () => completePage());

    expect(
      cache()
        .get('selected')
        .items.map((item) => item.id),
    ).toEqual(['old', 'streamed']);
    expect(container.textContent).toContain('Persisted history');
    expect(container.textContent).toContain(streamed.text);
    expect(container.textContent).not.toContain('Stale partial response');
    // The page read before the bootstrap's cursor is read again. Once the
    // snapshot is in, the other active thread is warmed in the background
    // so a visit renders at once; the retired one is not.
    await vi.waitFor(() => expect(requestedThreads()).toEqual(['selected', 'selected', 'other']));

    await act(async () =>
      container.querySelector<HTMLButtonElement>('[data-thread="other"] .thread-select')!.click(),
    );
    expect(requestedThreads()).toEqual(['selected', 'selected', 'other']);
    // The selected thread stays warm after leaving it.
    expect(cache().get('selected')).toMatchObject({ loaded: true, loading: false });
    expect(container.textContent).not.toContain(streamed.text);
    await act(async () =>
      container
        .querySelector<HTMLButtonElement>('[data-thread="selected"] .thread-select')!
        .click(),
    );
    expect(requestedThreads()).toEqual(['selected', 'selected', 'other']);
    expect(container.textContent).toContain('Persisted history');

    // A reconnect rereads only the currently subscribed thread immediately;
    // idle warm threads refresh lazily in the background when revisited.
    const resumed = { ...streamed, text: 'Grew while the link was down' };
    pending.serve({
      threadId: 'selected',
      items: [message('old', 1, 'Persisted history'), resumed],
      before: null,
    });
    await act(async () => native.listeners.get('river-pilot-resync')!({ payload: null }));
    await vi.waitFor(() => expect(container.textContent).toContain(resumed.text));
    expect(requestedThreads().slice(3)).toEqual(['selected']);

    // Revisiting the idle warm thread triggers its background refresh without losing its cached state.
    await act(async () =>
      container.querySelector<HTMLButtonElement>('[data-thread="other"] .thread-select')!.click(),
    );
    await vi.waitFor(() => expect(requestedThreads().slice(3)).toEqual(['selected', 'other']));
  },
);

it('bounds startup prefetch to at most 3 local MRU active threads with 0 remote or background details prefetches', async () => {
  const localActive = Array.from({ length: 25 }, (_, i) => ({
    ...thread(`local-${i}`),
    host: i % 2 === 0 ? undefined : 'self',
    lastUsedAt: `2026-12-01T00:${String(i).padStart(2, '0')}:00Z`,
  }));
  const remoteActive = Array.from({ length: 25 }, (_, i) => ({
    ...thread(`remote-${i}`),
    host: 'peer-host',
    lastUsedAt: `2026-12-02T00:${String(i).padStart(2, '0')}:00Z`,
  }));
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => {
    pending.page.resolve({
      threadId: 'selected',
      items: [message('m1', 1, 'Selected content')],
      before: null,
    });
    pending.serve({
      threadId: 'selected',
      items: [message('m1', 1, 'Selected content')],
      before: null,
    });
    pending.complete(undefined, '/tmp/project', [
      thread('selected'),
      ...localActive,
      ...remoteActive,
    ]);
  });
  await vi.waitFor(() =>
    expect(requestedThreads()).toEqual([
      'selected',
      'selected',
      'local-24',
      'local-23',
      'local-22',
    ]),
  );
  // No remote threads were prefetched and no details RPCs were fired for background threads.
  expect(requestedThreads().some((id) => String(id).startsWith('remote-'))).toBe(false);
  expect(vi.mocked(workflow).mock.calls.filter(([, kind]) => kind === 'details')).toEqual([]);
});

it.each([
  ['clientOnly', { state: 'connected', host: 'remote-box', clientOnly: true, rttMs: 5 }],
  ['high RTT sample', { state: 'connected', host: 'remote-box', rttMs: 12, samples: [8, 35] }],
] as const)('skips background startup prefetch when attach is %s', async (_label, attachState) => {
  vi.mocked(backend).mockImplementation(async (method: string) =>
    method === 'attach' ? attachState : { docs: [], skills: [], invalidSkills: [] },
  );
  const localActive = Array.from({ length: 5 }, (_, i) => ({
    ...thread(`local-${i}`),
    lastUsedAt: `2026-12-01T00:${String(i).padStart(2, '0')}:00Z`,
  }));
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => {
    pending.page.resolve({
      threadId: 'selected',
      items: [message('m1', 1, 'Selected content')],
      before: null,
    });
    pending.serve({
      threadId: 'selected',
      items: [message('m1', 1, 'Selected content')],
      before: null,
    });
    pending.complete(undefined, '/tmp/project', [thread('selected'), ...localActive]);
  });
  await act(async () => new Promise((resolve) => setTimeout(resolve, 20)));
  expect(requestedThreads()).toEqual(['selected', 'selected']);
});

it('reconciles completed daemon-owned tools across a full reload before revisiting an idle thread', async () => {
  const runningTool: Item = {
    id: 'local-tool',
    seq: 1,
    threadId: 'other',
    kind: 'tool',
    state: 'running',
    text: 'running...',
    tool: { name: 'bash', arguments: { command: 'sleep 10' } },
  };
  const postReload = Array.from({ length: 100 }, (_, i) => ({
    id: `m-${i + 2}`,
    seq: i + 2,
    threadId: 'other',
    kind: 'assistant' as const,
    state: 'complete' as const,
    text: `Message ${i + 2}`,
  }));
  let reloaded = false;
  const pending = startup();
  const baseInvoke = native.invoke.getMockImplementation()!;
  native.invoke.mockImplementation((command, args) => {
    if (command === 'reconnect_now') return Promise.resolve();
    if (command === 'transcript_page' && args?.threadId === 'other') {
      return Promise.resolve(
        reloaded
          ? { threadId: 'other', items: postReload, before: 2 }
          : { threadId: 'other', items: [runningTool], before: null },
      );
    }
    if (command === 'rows' && reloaded) {
      return Promise.resolve({
        entries: [
          rowEntry('threads', 'selected', 'selected', { id: 'selected', body: thread('selected') }),
          rowEntry('threads', 'other', 'other', { id: 'other', body: thread('other') }),
        ],
        through: 10,
      });
    }
    return baseInvoke(command, args);
  });

  await act(async () => root.render(<App />));
  await act(async () => {
    pending.page.resolve({
      threadId: 'selected',
      items: [message('m1', 1, 'Selected content')],
      before: null,
    });
    pending.serve({
      threadId: 'selected',
      items: [message('m1', 1, 'Selected content')],
      before: null,
    });
    pending.complete(undefined, '/tmp/project', [thread('selected'), thread('other')]);
  });
  await vi.waitFor(() =>
    expect(
      cache()
        .get('other')
        .items.find((entry) => entry.id === 'local-tool')?.state,
    ).toBe('running'),
  );

  // Full reload (⇧⌘R) returns fresh bootstrap rows without the completed tool.
  reloaded = true;
  await act(async () => native.listeners.get('river-pilot-refresh')!({ payload: 'refresh-all' }));
  await vi.waitFor(() =>
    expect(
      cache()
        .get('other')
        .items.find((entry) => entry.id === 'local-tool'),
    ).toBeUndefined(),
  );

  // Over a full page of new messages arrives while `other` is idle, then the user revisits it.
  await act(async () => {
    for (const next of postReload) emit({ kind: 'item', threadId: 'other', item: next });
  });
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-thread="other"] .thread-select')!.click(),
  );
  await vi.waitFor(() => expect(cache().get('other').before).toBe(2));
  expect(
    cache()
      .get('other')
      .items.find((entry) => entry.id === 'local-tool'),
  ).toBeUndefined();
});

it.each(['snapshot failure', 'unmount'] as const)(
  'releases the selected startup transcript subscription on %s',
  async (ending) => {
    const pending = startup();
    await act(async () => root.render(<App />));
    await act(async () =>
      pending.page.resolve({
        threadId: 'selected',
        items: [message('old', 1, 'Persisted history')],
        before: null,
      }),
    );
    expect(cache().get('selected').loaded).toBe(true);
    if (ending === 'snapshot failure') {
      clearDebugErrors();
      await act(async () => pending.snapshot.reject(new Error('Snapshot unavailable')));
      expect(debugErrors().at(-1)).toContain('Snapshot unavailable');
    } else {
      await act(async () => root.unmount());
      mounted = false;
      expect(native.listeners.size).toBe(0);
      await act(async () => pending.complete());
    }
    // The startup subscription is released; the page stays warm for the
    // next visit and nothing is fetched again.
    expect(cache().get('selected')).toMatchObject({ loaded: true, loading: false });
    expect(requestedThreads()[0]).toEqual('selected');
  },
);

it.each([false, true])(
  'puts the unread toggle first for a thread with unread=%s',
  async (unread) => {
    const pending = startup();
    await act(async () => root.render(<App />));
    await act(async () => pending.complete());
    await act(async () =>
      emit({ kind: 'thread', threadId: 'other', thread: { ...thread('other'), unread } }),
    );
    await act(async () => {
      container
        .querySelector('[data-thread="other"]')!
        .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 20, clientY: 20 }));
    });
    const first = container.querySelector<HTMLButtonElement>('.context-menu [role="menuitem"]')!;
    expect(first.textContent).toBe(unread ? 'Mark as read' : 'Mark as unread');
    await act(async () => first.click());
    expect(appAction).toHaveBeenCalledWith(
      { action: 'set_unread', id: 'other', unread: !unread },
      undefined,
    );
  },
);

it('retargets the right-clicked thread and follows its live busy state', async () => {
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  const target = { ...thread('other'), warp: 'warp' };
  await act(async () => {
    await emit({ kind: 'thread', threadId: target.id, thread: target });
  });
  const openMenu = async () => {
    await act(async () => {
      container
        .querySelector('[data-thread="other"]')!
        .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 20, clientY: 20 }));
    });
    return [...container.querySelectorAll<HTMLButtonElement>('.context-menu [role="menuitem"]')];
  };
  const entries = await openMenu();
  const labels = entries.map((entry) => entry.textContent);
  for (const removed of [
    'Remove from warp',
    'Copy record path',
    'Reveal worktree in Finder',
    'New worktree',
  ]) {
    expect(labels).not.toContain(removed);
  }
  await act(async () =>
    entries.find((entry) => entry.textContent === 'Change workspace…')!.click(),
  );
  expect(container.querySelector('.context-menu')).toBeNull();
  const dialog = document.querySelector('[role="dialog"][aria-label="Change workspace"]')!;
  const workspace = dialog.querySelector<HTMLInputElement>('[aria-label="Workspace"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
      workspace,
      '/workspace/project',
    );
    workspace.dispatchEvent(new Event('input', { bubbles: true }));
    await emit({ kind: 'thread', threadId: target.id, thread: { ...target, status: 'running' } });
  });
  expect(dialog.querySelector<HTMLButtonElement>('[type="submit"]')!.disabled).toBe(true);
  await act(async () => emit({ kind: 'thread', threadId: target.id, thread: target }));
  await act(async () =>
    dialog.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })),
  );
  expect(workflow).toHaveBeenCalledWith('other', 'bind', { cwd: '/workspace/project' });
  expect(document.querySelector('[aria-label="Change workspace"]')).toBeNull();
  expect(container.querySelector('.thread-row.selected')?.getAttribute('data-thread')).toBe(
    'selected',
  );
  await act(async () =>
    emit({ kind: 'thread', threadId: target.id, thread: { ...target, status: 'running' } }),
  );
  expect(
    (await openMenu()).find((entry) => entry.textContent === 'Change workspace…')!.disabled,
  ).toBe(true);
});

it('reads one snapshot at a time when peers sync, and keeps a peer event that arrives meanwhile', async () => {
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  const reads: ((snapshot: Record<string, unknown>) => void)[] = [];
  const base = native.invoke.getMockImplementation()!;
  native.invoke.mockImplementation((command, args) =>
    command === 'snapshot' ? new Promise((resolve) => reads.push(resolve)) : base(command, args),
  );
  const peer = { ...thread('peer-thread'), host: 'other-host', title: 'Before the sync' };
  const snapshot = (threads: Thread[]) => ({
    welcome: { threadId: null, dismissed: true },
    config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
    threads,
    items: [],
    queued: [],
    alerts: {},
  });
  await act(async () => {
    native.listeners.get('river-pilot-peer-synced')!({ payload: { host: 'other-host' } });
    native.listeners.get('river-pilot-peer-synced')!({ payload: { host: 'other-host' } });
  });
  expect(reads).toHaveLength(1);
  await act(async () =>
    native.listeners.get('river-pilot-event')!({
      payload: {
        kind: 'thread',
        threadId: peer.id,
        thread: { ...peer, title: 'Renamed meanwhile' },
      },
    }),
  );
  await act(async () => reads.shift()!(snapshot([peer])));
  expect(container.textContent).toContain('Renamed meanwhile');
  expect(reads).toHaveLength(1);
  await act(async () => reads.shift()!(snapshot([{ ...peer, title: 'Renamed meanwhile' }])));
  expect(reads).toHaveLength(0);
  expect(container.textContent).toContain('Renamed meanwhile');
});

it("tells views, the outbox among them, of a peer's events that arrived before the rows", async () => {
  const pending = startup();
  await act(async () => root.render(<App />));
  const heard: unknown[] = [];
  const stop = rowsStore.onChanges((changes) =>
    heard.push(...changes.events.map(({ body }) => body)),
  );
  const acknowledged = {
    kind: 'item',
    threadId: 'peer-thread',
    item: { id: 'sent', threadId: 'peer-thread', kind: 'user', state: 'complete', text: 'sent' },
  };
  try {
    await act(async () => native.listeners.get('river-pilot-event')!({ payload: acknowledged }));
    expect(heard).toEqual([]);
    await act(async () => pending.complete());
    expect(heard).toContainEqual(acknowledged);
  } finally {
    stop();
  }
});

it('keeps a needs update that arrives while a peer sync reads the snapshot', async () => {
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  const reads: ((snapshot: Record<string, unknown>) => void)[] = [];
  const base = native.invoke.getMockImplementation()!;
  native.invoke.mockImplementation((command, args) =>
    command === 'snapshot' ? new Promise((resolve) => reads.push(resolve)) : base(command, args),
  );
  const peer = { ...thread('peer-thread'), host: 'other-host', delegate: true };
  const need: NeedsHuman = {
    id: 'need-1',
    dismissed: false,
    version: '1',
    kind: 'decision',
    declaredKind: 'decision',
    title: 'Pick one',
    url: '',
    threadId: peer.id,
    threadTitle: peer.title,
    since: '2026-11-04T00:00:00Z',
    question: {
      id: 'q-1',
      threadId: peer.id,
      kind: 'question',
      state: 'pending',
      text: 'Pick one?',
      request: {
        id: 'q-1',
        question: true,
        blocking: false,
        questions: [{ id: 'q-1', question: 'Pick one?', options: ['A', 'B'] }],
      },
    },
  };
  await act(async () =>
    native.listeners.get('river-pilot-peer-synced')!({ payload: { host: 'other-host' } }),
  );
  await act(async () => native.listeners.get('river-pilot-needs-human')!({ payload: [need] }));
  await act(async () =>
    reads.shift()!({
      welcome: { threadId: null, dismissed: true },
      config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
      threads: [peer],
      items: [],
      queued: [],
      alerts: {},
      needsHuman: [],
    }),
  );
  expect(container.querySelector('[aria-label="1 needs you · Open thread"]')).not.toBeNull();
});

it('scopes each sidebar badge to its own open items across hosts, matching its DecisionDock 1:1', async () => {
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () =>
    pending.complete(undefined, undefined, [
      { ...thread('mac-chief'), title: 'Mac Chief of Staff', delegate: true },
      { ...thread('eda-chief'), host: 'eda', title: 'Chief of Staff', delegate: true },
      { ...thread('eda-sibling'), host: 'eda', title: 'Simulation micro deltas' },
      { ...thread('eda-retired'), host: 'eda', title: 'Retired work', placement: 'retired' },
      { ...thread('vm-chief'), host: 'vm', title: 'Devbox Chief of Staff', delegate: true },
    ]),
  );
  const decisionNeed = (id: string, threadId: string, ownerHost?: string): NeedsHuman => ({
    id: `decision:${threadId}:${id}`,
    dismissed: false,
    version: '1',
    kind: 'decision',
    declaredKind: 'decision',
    title: id,
    url: `thread:${threadId}`,
    threadId,
    threadTitle: threadId,
    ownerHost,
    since: '2026-12-07T00:00:00Z',
    question: {
      id,
      threadId,
      kind: 'question',
      state: 'pending',
      text: `Decide ${id}?`,
      request: {
        id,
        question: true,
        blocking: false,
        questions: [{ id, question: `Decide ${id}?`, options: ['Yes', 'No'] }],
      },
    },
  });
  const edaDecisions = Array.from({ length: 16 }, (_, index) =>
    decisionNeed(`eda-q-${index}`, 'eda-chief', 'eda'),
  );
  const allNeeds: NeedsHuman[] = [
    ...edaDecisions,
    // PR approval on eda-chief stays in global Needs you, not eda-chief's sidebar badge.
    {
      id: 'eda-pr',
      dismissed: false,
      version: '1',
      kind: 'pr_approval',
      declaredKind: 'pr_approval',
      title: 'Merge PR #42',
      url: 'https://github.com/acme/app/pull/42',
      threadId: 'eda-chief',
      threadTitle: 'Chief of Staff',
      ownerHost: 'eda',
      since: '2026-12-07T00:00:00Z',
    },
    // Sibling and retired threads on eda must not roll onto eda-chief.
    {
      id: 'item:eda-sibling:sq-1',
      dismissed: false,
      version: 'sq-1',
      kind: 'question',
      itemId: 'sq-1',
      title: 'Approve delta?',
      url: 'thread:eda-sibling',
      threadId: 'eda-sibling',
      threadTitle: 'Simulation micro deltas',
      ownerHost: 'eda',
      since: '2026-12-07T00:00:00Z',
    },
    decisionNeed('retired-q-1', 'eda-retired', 'eda'),
    // Other hosts each show their own exact count.
    decisionNeed('vm-q-1', 'vm-chief', 'vm'),
    decisionNeed('mac-q-1', 'mac-chief'),
    decisionNeed('mac-q-2', 'mac-chief'),
  ];
  await act(async () =>
    native.listeners.get('river-pilot-needs-human')!({
      payload: allNeeds,
    }),
  );
  const badge = (id: string) =>
    container.querySelector<HTMLButtonElement>(`[data-thread="${id}"] .thread-needs-human`);
  expect(badge('eda-chief')?.textContent).toBe('16');
  expect(badge('eda-chief')?.getAttribute('title')).toBe('16 need you · Open thread');
  expect(badge('eda-sibling')?.textContent).toBe('1');
  expect(badge('eda-sibling')?.getAttribute('title')).toBe('1 needs you · Open thread');
  expect(badge('vm-chief')?.textContent).toBe('1');
  expect(badge('mac-chief')?.textContent).toBe('2');

  // Clicking an unselected thread's badge opens that thread without opening Needs you,
  // and DecisionDock matches 16 == 16.
  const openedViews: string[] = [];
  const onOpenView = (event: Event) => openedViews.push((event as CustomEvent<string>).detail);
  window.addEventListener(OPEN_WORKSPACE_VIEW, onOpenView);
  try {
    await act(async () => badge('eda-chief')!.click());
    expect(openedViews).toEqual([]);
    expect(container.querySelector('[data-thread="eda-chief"].selected')).not.toBeNull();
    expect(badge('eda-chief')?.getAttribute('title')).toBe('16 need you · Open Needs you');
    expect(container.querySelector('.decision-dock .dock-count')?.textContent).toBe('16');

    // Holding an answer locally lowers both the sidebar badge and DecisionDock before host confirmation.
    await act(async () =>
      loadOutbox(
        [],
        [
          {
            id: 'ans-0',
            host: 'eda',
            threadId: 'eda-chief',
            question: 'eda-q-0',
            answers: { 'eda-q-0': { selected: ['Yes'], text: '' } },
            createdAt: '2026-12-07T00:01:00Z',
          },
        ],
      ),
    );
    expect(badge('eda-chief')?.textContent).toBe('15');
    expect(container.querySelector('.decision-dock .dock-count')?.textContent).toBe('15');

    // Clicking the selected thread's badge opens Needs you, and global Needs you still receives every item.
    await act(async () => badge('eda-chief')!.click());
    expect(openedViews).toEqual(['needs']);
    expect(vi.mocked(RecordPane).mock.lastCall?.[0].needsHuman).toHaveLength(allNeeds.length);

    // Resolving a local thread's question via river-pilot-rows drops both its badge and DecisionDock
    // before the separate river-pilot-needs-human snapshot catches up.
    await act(async () => badge('mac-chief')!.click());
    expect(badge('mac-chief')?.textContent).toBe('2');
    expect(container.querySelector('.decision-dock .dock-count')?.textContent).toBe('2');
    const resolvedMacQuestion: Item = {
      ...allNeeds.find((each) => each.question?.id === 'mac-q-1')!.question!,
      state: 'resolved',
    };
    await act(async () => emit({ kind: 'item', threadId: 'mac-chief', item: resolvedMacQuestion }));
    expect(badge('mac-chief')?.textContent).toBe('1');
    expect(container.querySelector('.decision-dock .dock-count')?.textContent).toBe('1');
  } finally {
    window.removeEventListener(OPEN_WORKSPACE_VIEW, onOpenView);
    await act(async () => loadOutbox([], []));
  }
});

it('keeps resolved control items pruned against snapshot.needsHuman across resync when no live needs event arrived', async () => {
  const decisionNeed: NeedsHuman = {
    id: 'decision:selected:q-1',
    dismissed: false,
    version: '1',
    kind: 'decision',
    declaredKind: 'decision',
    title: 'Ship?',
    url: 'thread:selected',
    threadId: 'selected',
    threadTitle: 'selected',
    since: '2026-12-07T00:00:00Z',
    question: {
      id: 'q-1',
      threadId: 'selected',
      kind: 'question',
      state: 'pending',
      text: 'Ship?',
      request: {
        id: 'q-1',
        question: true,
        blocking: false,
        questions: [{ id: 'q-1', question: 'Ship?', options: ['Yes', 'No'] }],
      },
    },
  };
  const pending = startup();
  const base = native.invoke.getMockImplementation()!;
  let resyncing = false;
  native.invoke.mockImplementation((command, args) => {
    if (resyncing && command === 'rows') {
      return Promise.resolve({
        entries: [
          rowEntry('threads', 'selected', 'selected', { id: 'selected', body: thread('selected') }),
        ],
        through: seq,
      });
    }
    if (resyncing && command === 'snapshot') {
      return Promise.resolve({
        warps: [],
        welcome: { threadId: null, dismissed: true },
        config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
        configPath: '/tmp/config.toml',
        home: '/tmp',
        project: null,
        launchThreads: null,
        error: null,
        needsHuman: [decisionNeed],
      });
    }
    return base(command, args);
  });
  await act(async () => root.render(<App />));
  await act(async () => {
    pending.rows.resolve({
      entries: [
        rowEntry('threads', 'selected', 'selected', { id: 'selected', body: thread('selected') }),
      ],
      through: 1,
    });
    pending.snapshot.resolve({
      warps: [],
      welcome: { threadId: null, dismissed: true },
      config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
      configPath: '/tmp/config.toml',
      home: '/tmp',
      project: null,
      launchThreads: null,
      error: null,
      needsHuman: [decisionNeed],
    });
  });
  expect(container.querySelector('[data-thread="selected"] .thread-needs-human')?.textContent).toBe(
    '1',
  );
  // Resolve via river-pilot-rows while no live river-pilot-needs-human event has arrived.
  await act(async () =>
    emit({
      kind: 'item',
      threadId: 'selected',
      item: { ...decisionNeed.question!, state: 'resolved' },
    }),
  );
  expect(container.querySelector('[data-thread="selected"] .thread-needs-human')).toBeNull();
  // A resync whose snapshot still carries the stale decision must not drop the tracked resolution.
  resyncing = true;
  await act(async () => native.listeners.get('river-pilot-resync')!({ payload: null }));
  expect(container.querySelector('[data-thread="selected"] .thread-needs-human')).toBeNull();
});

it('reuses expanded rows after search and reveals updates received while hidden', async () => {
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  const box = container.querySelector<HTMLInputElement>('.thread-search')!;
  const row = () => container.querySelector<HTMLElement>('nav .thread-row[data-thread="other"]')!;
  const original = row();
  const nav = original.closest('nav')!;
  nav.scrollTop = 300;
  nav.dispatchEvent(new Event('scroll'));
  expect(nav.hasAttribute('data-scrolled')).toBe(true);
  const search = (value: string) =>
    act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(box, value);
      box.dispatchEvent(new Event('input', { bubbles: true }));
    });
  await search('other');
  expect(container.querySelector('.search-pane')).not.toBeNull();
  expect(nav.style.display).toBe('none');
  await act(async () =>
    emit({ kind: 'thread', threadId: 'other', thread: { ...thread('other'), title: 'New title' } }),
  );
  await search('');
  expect(container.querySelector('.search-pane')).toBeNull();
  expect(row()).toBe(original);
  expect(nav.style.display).not.toBe('none');
  expect(nav.scrollTop).toBe(0);
  expect(nav.hasAttribute('data-scrolled')).toBe(false);
  expect(row().querySelector('.thread-label')!.textContent).toContain('New title');
});

it('keeps the open chief identifiable to Sortie while its warp is folded', async () => {
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () =>
    pending.complete(
      undefined,
      undefined,
      [{ ...thread('selected'), delegate: true, warp: 'staff' }],
      [{ id: 'staff', name: 'Staff', color: 1 }],
    ),
  );
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-warp="staff"] .warp-toggle')!.click(),
  );
  const original = document.documentElement.getAttribute('data-palette');
  try {
    await act(async () => document.documentElement.setAttribute('data-palette', 'sortie'));
    const agent = container.querySelector<HTMLElement>('.sidebar .thread-row.selected');
    expect(agent?.dataset.thread).toBe('selected');
    expect(agent?.dataset.status).toBe('idle');
    expect(agent?.querySelector('.thread-delegate')).not.toBeNull();
    expect(agent?.closest<HTMLElement>('.thread-family')?.style.display).toBe('none');
  } finally {
    await act(async () => {
      if (original === null) document.documentElement.removeAttribute('data-palette');
      else document.documentElement.setAttribute('data-palette', original);
    });
  }
});

it('rolls hidden thread badges onto a collapsed warp header and clears it when expanded', async () => {
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () =>
    pending.complete(
      undefined,
      undefined,
      [
        { ...thread('chief'), title: 'Chief of Staff', delegate: true, warp: 'staff' },
        { ...thread('worker-a'), title: 'Worker A', warp: 'infra' },
        { ...thread('worker-b'), title: 'Worker B', warp: 'infra' },
      ],
      [
        { id: 'staff', name: 'Staff', color: 1 },
        { id: 'infra', name: 'Infra', color: 2 },
      ],
    ),
  );
  const questionNeed = (threadId: string, itemId: string): NeedsHuman => ({
    id: `item:${threadId}:${itemId}`,
    dismissed: false,
    version: itemId,
    kind: 'question',
    itemId,
    title: `Ask ${itemId}?`,
    url: `thread:${threadId}`,
    threadId,
    threadTitle: threadId,
    since: '2026-12-07T00:00:00Z',
  });
  await act(async () =>
    native.listeners.get('river-pilot-needs-human')!({
      payload: [
        questionNeed('chief', 'c-1'),
        questionNeed('worker-a', 'a-1'),
        questionNeed('worker-a', 'a-2'),
        questionNeed('worker-b', 'b-1'),
      ],
    }),
  );
  // Expanded: Chief of Staff shows strictly its own 1, and Infra header shows no duplicate badge.
  expect(container.querySelector('[data-thread="chief"] .thread-needs-human')?.textContent).toBe(
    '1',
  );
  expect(
    container.querySelector('[data-warp="infra"] .warp-header .thread-needs-human'),
  ).toBeNull();
  // Collapse Infra: its header shows 3 (2 + 1), while Chief of Staff stays 1.
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-warp="infra"] .warp-toggle')!.click(),
  );
  const warpBadge = container.querySelector<HTMLButtonElement>(
    '[data-warp="infra"] .warp-header .thread-needs-human',
  );
  const family = container.querySelector<HTMLElement>('[data-warp="infra"] .thread-family')!;
  expect(family.style.display).toBe('none');
  expect(warpBadge?.textContent).toBe('3');
  expect(warpBadge?.getAttribute('title')).toBe('3 need you in Infra · Expand');
  expect(container.querySelector('[data-thread="chief"] .thread-needs-human')?.textContent).toBe(
    '1',
  );
  // Rows can change while folded. On reveal the badge and current title must agree.
  await act(async () =>
    emit({
      kind: 'thread',
      threadId: 'worker-b',
      thread: { ...thread('worker-b'), title: 'Updated B', warp: 'infra' },
    }),
  );
  expect(family.style.display).toBe('none');
  // Clicking the collapsed warp badge expands the warp and removes the header badge.
  await act(async () => warpBadge!.click());
  expect(container.querySelector('[data-warp="infra"] .thread-family')).toBe(family);
  expect(family.style.display).not.toBe('none');
  expect(container.querySelector('[data-thread="worker-b"] .thread-label')?.textContent).toContain(
    'Updated B',
  );
  expect(
    container.querySelector('[data-warp="infra"] .warp-header .thread-needs-human'),
  ).toBeNull();
  expect(container.querySelector('[data-thread="worker-a"] .thread-needs-human')?.textContent).toBe(
    '2',
  );
  expect(container.querySelector('[data-thread="worker-b"] .thread-needs-human')?.textContent).toBe(
    '1',
  );
});

it('keeps an old idle thread with an unanswered non-blocking decision unfolded and counted on its collapsed warp header', async () => {
  const old = '2026-01-01T00:00:00Z';
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () =>
    pending.complete(
      undefined,
      undefined,
      [
        { ...thread('selected'), title: 'Selected', warp: 'other' },
        { ...thread('running'), title: 'Running', status: 'running', warp: 'infra' },
        ...Array.from({ length: 6 }, (_, index) => ({
          ...thread(`idle-${index}`),
          title: `Idle ${index}`,
          lastUsedAt: old,
          warp: 'infra',
        })),
      ],
      [
        { id: 'other', name: 'Other', color: 1 },
        { id: 'infra', name: 'Infra', color: 2 },
      ],
    ),
  );
  const decisionNeed: NeedsHuman = {
    id: 'decision:idle-2:q-nb',
    dismissed: false,
    version: '1',
    kind: 'decision',
    declaredKind: 'decision',
    title: 'Pick rollout',
    url: 'thread:idle-2',
    threadId: 'idle-2',
    threadTitle: 'Idle 2',
    since: '2026-12-07T00:00:00Z',
    question: {
      id: 'q-nb',
      threadId: 'idle-2',
      kind: 'question',
      state: 'pending',
      text: 'Pick rollout?',
      request: {
        id: 'q-nb',
        question: true,
        blocking: false,
        questions: [{ id: 'q-nb', question: 'Pick rollout?', options: ['A', 'B'] }],
      },
    },
  };
  await act(async () =>
    native.listeners.get('river-pilot-needs-human')!({ payload: [decisionNeed] }),
  );
  // The other 5 quiet idle threads fold away, but idle-2 stays visible with its badge.
  expect(container.querySelector('[data-warp="infra"] .thread-fold')?.textContent).toBe('5 idle');
  expect(container.querySelector('[data-thread="idle-2"] .thread-needs-human')?.textContent).toBe(
    '1',
  );
  // Collapsing Infra keeps idle-2's count on the warp header.
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-warp="infra"] .warp-toggle')!.click(),
  );
  expect(
    container.querySelector('[data-warp="infra"] .warp-header .thread-needs-human')?.textContent,
  ).toBe('1');
});

it('shows all idle threads without any fold button when sidebar.foldIdle is off, keeps Needs you working, and respects saved config on remount', async () => {
  const old = '2026-01-01T00:00:00Z';
  const threads = [
    { ...thread('selected'), title: 'Selected', warp: 'other' },
    { ...thread('running'), title: 'Running', status: 'running' as const, warp: 'infra' },
    { ...thread('waiting'), title: 'Waiting', status: 'waiting' as const, warp: 'infra' },
    ...Array.from({ length: 6 }, (_, index) => ({
      ...thread(`idle-${index}`),
      title: `Idle ${index}`,
      lastUsedAt: old,
      warp: 'infra',
    })),
  ];
  const warps = [
    { id: 'other', name: 'Other', color: 1 },
    { id: 'infra', name: 'Infra', color: 2 },
  ];

  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete(undefined, undefined, threads, warps));

  // Default (foldIdle: true): 6 old idle threads fold behind the "6 idle" button.
  expect(container.querySelector('[data-warp="infra"] .thread-fold')?.textContent).toBe('6 idle');
  expect(container.querySelector('[data-thread="idle-0"]')).toBeNull();

  // Clicking the fold button expands them and shows "Hide idle".
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-warp="infra"] .thread-fold')!.click(),
  );
  expect(container.querySelector('[data-warp="infra"] .thread-fold')?.textContent).toBe(
    'Hide idle',
  );
  expect(container.querySelector('[data-thread="idle-0"]')).not.toBeNull();

  // Turning sidebar.foldIdle off hides even the "Hide idle" button while keeping every idle thread
  // shown. The Needs you tab is turned on too, for the check below.
  await act(async () =>
    native.listeners.get('river-pilot-config')!({
      payload: { ...defaultConfig, sidebar: { foldIdle: false }, sidebarTabs: { needsYou: true } },
    }),
  );
  expect(container.querySelectorAll('.thread-fold')).toHaveLength(0);
  for (let i = 0; i < 6; i++) {
    expect(container.querySelector(`[data-thread="idle-${i}"]`)).not.toBeNull();
  }

  // Needs you still filters out idle and running threads when foldIdle is off.
  const needsTab = [...container.querySelectorAll<HTMLButtonElement>('.sidebar-focus button')].find(
    (button) => button.textContent?.startsWith('Needs you'),
  )!;
  await act(async () => needsTab.click());
  expect(container.querySelector('[data-thread="waiting"]')).not.toBeNull();
  expect(container.querySelector('[data-thread="idle-0"]')).toBeNull();
  expect(container.querySelector('[data-thread="running"]')).toBeNull();
  expect(container.querySelectorAll('.thread-fold')).toHaveLength(0);

  // Switch back to All before remounting so persisted sidebar.foldIdle: false is verified on fresh mount.
  const allTab = [...container.querySelectorAll<HTMLButtonElement>('.sidebar-focus button')].find(
    (button) => button.textContent?.startsWith('All'),
  )!;
  await act(async () => allTab.click());

  // Remounting from a saved sidebar.foldIdle = false snapshot starts unfolded with zero fold buttons.
  await act(async () => root.unmount());
  root = createRoot(container);
  const reloaded = startup();
  await act(async () => root.render(<App />));
  await act(async () =>
    reloaded.complete(undefined, undefined, threads, warps, CLOSABLE_TABLES, {
      sidebar: { foldIdle: false },
    }),
  );
  expect(container.querySelectorAll('.thread-fold')).toHaveLength(0);
  for (let i = 0; i < 6; i++) {
    expect(container.querySelector(`[data-thread="idle-${i}"]`)).not.toBeNull();
  }

  // An older daemon omitting `sidebar` falls back to folding as before.
  await act(async () =>
    native.listeners.get('river-pilot-config')!({
      payload: { ...defaultConfig, sidebar: undefined },
    }),
  );
  expect(container.querySelector('[data-warp="infra"] .thread-fold')?.textContent).toBe('6 idle');
  expect(container.querySelector('[data-thread="idle-0"]')).toBeNull();
});

it('shows the Needs you tab only where Settings turns it on, and falls back to All when turned off', async () => {
  const threads = [
    { ...thread('selected'), title: 'Selected' },
    { ...thread('quiet'), title: 'Quiet' },
    { ...thread('running'), title: 'Running', status: 'running' as const },
    { ...thread('waiting'), title: 'Waiting', status: 'waiting' as const },
    { ...thread('failed'), title: 'Failed', status: 'failed' as const },
  ];
  const everything = threads.map((each) => each.id).sort();
  const listed = () =>
    [...container.querySelectorAll<HTMLElement>('nav .thread-row[data-thread]')].map(
      (row) => row.dataset.thread,
    );
  const switcher = () => container.querySelector('[role="radiogroup"][aria-label="Threads shown"]');
  const tab = (name: string) =>
    [...container.querySelectorAll<HTMLButtonElement>('.sidebar-focus [role="radio"]')].find(
      (each) => each.textContent?.startsWith(name),
    )!;
  const configure = (sidebarTabs: Config['sidebarTabs']) =>
    act(async () =>
      native.listeners.get('river-pilot-config')!({ payload: { ...defaultConfig, sidebarTabs } }),
    );
  // A choice of Needs you that an earlier build saved.
  localStorage.setItem('river-pilot-sidebar-focus', 'needs');
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete(undefined, undefined, threads));

  // Off by default: no switch, and every thread listed.
  expect(switcher()).toBeNull();
  expect(listed().sort()).toEqual(everything);

  // On: the switch is back on the choice it kept. Needs you lists what waits on the user, the most
  // pressing first, keeps the open thread in view, and counts the families that wait.
  await configure({ needsYou: true });
  expect(switcher()).not.toBeNull();
  expect(tab('Needs you').getAttribute('aria-checked')).toBe('true');
  expect(tab('Needs you').querySelector('.focus-count')?.textContent).toBe('2');
  expect(listed()).toEqual(['waiting', 'failed', 'selected']);
  await act(async () => tab('All').click());
  expect(tab('All').getAttribute('aria-checked')).toBe('true');
  expect(listed().sort()).toEqual(everything);
  await act(async () => tab('Needs you').click());
  expect(listed()).toEqual(['waiting', 'failed', 'selected']);
  expect(localStorage.getItem('river-pilot-sidebar-focus')).toBe('needs');

  // Turned off while Needs you is chosen: the switch goes, the list falls back to All, and the
  // switch comes back on All.
  await configure({ needsYou: false });
  expect(switcher()).toBeNull();
  expect(listed().sort()).toEqual(everything);
  expect(localStorage.getItem('river-pilot-sidebar-focus')).toBe('all');
  await configure({ needsYou: true });
  expect(tab('All').getAttribute('aria-checked')).toBe('true');
  expect(listed().sort()).toEqual(everything);

  // A host from before the setting shows no switch.
  await configure(undefined);
  expect(switcher()).toBeNull();
  expect(listed().sort()).toEqual(everything);
});

it('keeps an open split in the list under Needs you, and no group of only its hidden half', async () => {
  const threads = [
    { ...thread('lead'), title: 'Lead' },
    { ...thread('asking'), title: 'Asking', status: 'waiting' as const, warp: 'side' },
    // A finished delegation draws no row under its parent.
    {
      ...thread('done'),
      title: 'Done',
      parent: 'asking',
      delegation: 'finished' as const,
      warp: 'side',
    },
    { ...thread('idle'), title: 'Idle', warp: 'side' },
  ];
  localStorage.setItem('river-pilot-selected', 'asking');
  localStorage.setItem(
    'river-pilot-split',
    JSON.stringify({ left: 'lead', right: 'asking', ratio: 0.5, focus: 'right' }),
  );
  localStorage.setItem('river-pilot-sidebar-focus', 'needs');
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () =>
    pending.complete(
      undefined,
      undefined,
      threads,
      [{ id: 'side', name: 'Side', color: 2 }],
      CLOSABLE_TABLES,
      { sidebarTabs: { needsYou: true } },
    ),
  );
  expect(container.querySelector('.sidebar-focus [aria-checked="true"]')?.textContent).toMatch(
    /^Needs you/,
  );
  // The split's row stands where its quiet left thread's row is, with both pills.
  const pair = container.querySelector('nav .split-pair')!;
  expect(pair.querySelector('[data-pill-thread="lead"]')).not.toBeNull();
  expect(pair.querySelector('[data-pill-thread="asking"]')).not.toBeNull();
  // The waiting right thread's own row has no height, and nothing else in its warp waits, so the
  // warp is left out rather than drawn empty.
  expect(container.querySelector('nav [data-warp="side"]')).toBeNull();
});

it('docks a decision a peer sync lists in the open thread before Needs you lists it, without leaving the thread', async () => {
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => {
    pending.page.resolve({ threadId: 'selected', items: [], before: null });
    pending.complete();
  });
  const chief = { ...thread('chief'), host: 'other-host', title: 'Chief', delegate: true };
  const said = (seq: number, text: string): Item => ({
    ...message(`said-${seq}`, seq, text),
    threadId: chief.id,
  });
  const asked: Item = {
    id: 'asked',
    seq: 450,
    threadId: chief.id,
    kind: 'question',
    state: 'pending',
    text: 'Ship it?',
    request: {
      id: 'asked',
      question: true,
      blocking: false,
      questions: [{ id: 'asked', question: 'Ship it?', options: ['Yes', 'No'] }],
    },
  };
  let open: Item[] = [];
  let latest: TranscriptPage = { threadId: chief.id, items: [said(500, 'Before')], before: 400 };
  const base = native.invoke.getMockImplementation()!;
  native.invoke.mockImplementation((command, args) => {
    if (command === 'snapshot')
      return Promise.resolve({
        welcome: { threadId: null, dismissed: true },
        config: { ...defaultConfig, defaultWorkspace: '/tmp/project' },
        threads: [chief],
        items: open,
        queued: [],
        alerts: {},
        needsHuman: [],
      });
    if (command === 'transcript_page' && args?.threadId === chief.id)
      return Promise.resolve(latest);
    return base(command, args);
  });
  const synced = () =>
    act(async () =>
      native.listeners.get('river-pilot-peer-synced')!({ payload: { host: 'other-host' } }),
    );
  await synced();
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-thread="chief"] .thread-select')!.click(),
  );
  expect(container.querySelector('.messages')?.textContent).toContain('Before');
  expect(container.querySelector('.decision-dock')).toBeNull();
  // Asked while this window was away: older than the page the window reads again.
  open = [asked];
  latest = { threadId: chief.id, items: [said(700, 'After')], before: 650 };
  await synced();
  expect(container.querySelector('.messages')?.textContent).toContain('After');
  expect(container.querySelector('.decision-dock .dock-count')?.textContent).toBe('1');
});

it('reloads views when an unused thread gains content, and not for a streaming turn on a used one', async () => {
  const pending = startup();
  let views = 0;
  const base = native.invoke.getMockImplementation()!;
  native.invoke.mockImplementation((command, args) => {
    if (command !== 'views') return base(command, args);
    views += 1;
    return Promise.resolve({ outstandingRequests: [], closable: ['unused'] });
  });
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  const settle = () => act(() => new Promise((resolve) => setTimeout(resolve, SETTLE_MS * 2)));
  await settle();
  const before = views;
  await act(async () => {
    for (let index = 0; index < 200; index += 1) {
      emit({
        kind: 'item',
        threadId: 'selected',
        item: message(`streamed-${index}`, 1000 + index, `token ${index}`),
      });
    }
  });
  await settle();
  expect(views).toBe(before);
  await act(async () => {
    seq += 1;
    native.listeners.get('river-pilot-rows')!({
      payload: {
        entries: [
          rowEntry('prs', JSON.stringify(['unused', 'url']), 'unused', { thread_id: 'unused' }),
        ],
        through: seq,
      },
    });
  });
  await settle();
  expect(views).toBe(before + 1);
});

it('reloads views when a used thread loses content, which may leave it unused', async () => {
  const pending = startup();
  let views = 0;
  const base = native.invoke.getMockImplementation()!;
  native.invoke.mockImplementation((command, args) => {
    if (command !== 'views') return base(command, args);
    views += 1;
    return Promise.resolve({ outstandingRequests: [], closable: ['unused'] });
  });
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  const settle = () => act(() => new Promise((resolve) => setTimeout(resolve, SETTLE_MS * 2)));
  await settle();
  const remove = (thread: string) => {
    seq += 1;
    native.listeners.get('river-pilot-rows')!({
      payload: {
        entries: [{ tbl: 'prs', key: JSON.stringify([thread, 'url']), thread, seq, row: null }],
        through: seq,
      },
    });
  };
  const before = views;
  // A used thread may have lost the last row that made it used.
  await act(async () => remove('selected'));
  await settle();
  expect(views).toBe(before + 1);
});

async function reloadsFor(named: string[] | null) {
  const pending = startup();
  let views = 0;
  const base = native.invoke.getMockImplementation()!;
  native.invoke.mockImplementation((command, args) => {
    if (command !== 'views') return base(command, args);
    views += 1;
    return Promise.resolve({ outstandingRequests: [], closable: ['unused'] });
  });
  await act(async () => root.render(<App />));
  await act(async () => pending.complete(undefined, undefined, undefined, undefined, named));
  const settle = () => act(() => new Promise((resolve) => setTimeout(resolve, SETTLE_MS * 2)));
  await settle();
  const reloads = async (tbl: string) => {
    const before = views;
    seq += 1;
    await act(async () =>
      native.listeners.get('river-pilot-rows')!({
        payload: {
          entries: [
            rowEntry(tbl, JSON.stringify(['unused', tbl]), 'unused', { thread_id: 'unused' }),
          ],
          through: seq,
        },
      }),
    );
    await settle();
    return views > before;
  };
  return reloads;
}

it('follows exactly the tables its daemon names as making a thread used', async () => {
  const reloads = await reloadsFor(['watches']);
  expect(await reloads('prs')).toBe(false);
  expect(await reloads('watches')).toBe(true);
});

it('follows no such table for a daemon that names none', async () => {
  // A daemon from before the list: its window follows none, and the daemon
  // refuses to close a thread that became used.
  const reloads = await reloadsFor(null);
  expect(await reloads('watches')).toBe(false);
  expect(await reloads('prs')).toBe(false);
});

it('takes the tables that make a thread used from each snapshot, so a daemon upgraded across a reconnect is followed', async () => {
  const pending = startup();
  let views = 0;
  let upgraded = false;
  const base = native.invoke.getMockImplementation()!;
  native.invoke.mockImplementation(async (command, args) => {
    if (command === 'views') {
      views += 1;
      return { outstandingRequests: [], closable: ['unused'] };
    }
    if (command === 'snapshot' && upgraded)
      return { ...((await base(command, args)) as object), closableTables: ['watches'] };
    return base(command, args);
  });
  await act(async () => root.render(<App />));
  // Started against a daemon from before the list, which names none.
  await act(async () => pending.complete(undefined, undefined, undefined, undefined, null));
  const settle = () => act(() => new Promise((resolve) => setTimeout(resolve, SETTLE_MS * 2)));
  await settle();
  const reloads = async () => {
    const before = views;
    seq += 1;
    await act(async () =>
      native.listeners.get('river-pilot-rows')!({
        payload: {
          entries: [
            rowEntry('watches', JSON.stringify(['unused', 'w']), 'unused', {
              subscriber: 'unused',
            }),
          ],
          through: seq,
        },
      }),
    );
    await settle();
    return views > before;
  };
  expect(await reloads()).toBe(false);
  // The daemon is upgraded while the link is down: the snapshot the window
  // reads as it resyncs names the tables, and the window follows them.
  upgraded = true;
  await act(async () => native.listeners.get('river-pilot-resync')!({ payload: null }));
  await settle();
  expect(await reloads()).toBe(true);
});

it('reloads views for content that lands while a read of them is in flight', async () => {
  const pending = startup();
  // Each read of views waits until the test answers it.
  const reads: ((closable: string[]) => void)[] = [];
  const base = native.invoke.getMockImplementation()!;
  native.invoke.mockImplementation((command, args) =>
    command === 'views'
      ? new Promise((resolve) =>
          reads.push((closable) => resolve({ outstandingRequests: [], closable })),
        )
      : base(command, args),
  );
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  const settle = () => act(() => new Promise((resolve) => setTimeout(resolve, SETTLE_MS * 2)));
  await settle();
  while (reads.length) await act(async () => reads.shift()!([]));
  const touch = (tbl: string, thread: string) => {
    seq += 1;
    native.listeners.get('river-pilot-rows')!({
      payload: {
        entries: [rowEntry(tbl, JSON.stringify([thread, tbl]), thread, { thread_id: thread })],
        through: seq,
      },
    });
  };
  // A change to a row views follow starts a read, which the daemon decides
  // while the new thread is still unused.
  await act(async () => touch('requests', 'other'));
  await settle();
  expect(reads).toHaveLength(1);
  // Before it is answered, the thread gains content (a watch it subscribes
  // to), which that read did not see.
  await act(async () => touch('watches', 'fresh'));
  await act(async () => reads.shift()!(['fresh']));
  await settle();
  // So views are read again, and the thread is not left closable.
  expect(reads).toHaveLength(1);
  await act(async () => reads.shift()!([]));
  await settle();
  expect(reads).toHaveLength(0);
});

it('weighs content that lands just after a read of views against what it read', async () => {
  const pending = startup();
  const reads: ((closable: string[]) => void)[] = [];
  const base = native.invoke.getMockImplementation()!;
  native.invoke.mockImplementation((command, args) =>
    command === 'views'
      ? new Promise((resolve) =>
          reads.push((closable) => resolve({ outstandingRequests: [], closable })),
        )
      : base(command, args),
  );
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  const settle = () => act(() => new Promise((resolve) => setTimeout(resolve, SETTLE_MS * 2)));
  await settle();
  while (reads.length) await act(async () => reads.shift()!([]));
  const touch = (tbl: string, thread: string) => {
    seq += 1;
    native.listeners.get('river-pilot-rows')!({
      payload: {
        entries: [rowEntry(tbl, JSON.stringify([thread, tbl]), thread, { thread_id: thread })],
        through: seq,
      },
    });
  };
  await act(async () => touch('requests', 'other'));
  await settle();
  expect(reads).toHaveLength(1);
  // The read is answered and taken in, and content lands before the window
  // renders what it read: it is weighed against the read's answer.
  await act(async () => {
    reads.shift()!(['fresh']);
    for (let turn = 0; turn < 5; turn += 1) await Promise.resolve();
    touch('watches', 'fresh');
  });
  await settle();
  expect(reads).toHaveLength(1);
  await act(async () => reads.shift()!([]));
});

it('offers a Chief of Staff from the first icon when none acts for the user', async () => {
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  const mark = container.querySelector<HTMLButtonElement>('.sidebar-actions .chief-icon > button');
  expect(mark?.getAttribute('aria-label')).toBe('Set up a Chief of Staff');
  // Once, a hint under it says so; turned down, it stays away and the icon stays.
  const hint = () => document.querySelector('.chief-hint');
  expect(hint()?.textContent).toContain('Set up a Chief of Staff');
  const notNow = [...hint()!.querySelectorAll('button')].find(
    (button) => button.textContent === 'Not now',
  )!;
  await act(async () => notNow.click());
  expect(hint()).toBeNull();
  expect(localStorage.getItem('river-pilot-chief-hint')).toBe('seen');
  expect(container.querySelector('.sidebar-actions .chief-icon > button')).not.toBeNull();
});

it('offers no Chief of Staff to a user whose last one is retired', async () => {
  host({ ...thread('chief'), title: 'Chief of Staff', delegate: true, placement: 'retired' });
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  // The icon can still set up another.
  const mark = container.querySelector('.sidebar-actions .chief-icon > button');
  expect(mark?.getAttribute('aria-label')).toBe('Set up a Chief of Staff');
  expect(document.querySelector('.chief-hint')).toBeNull();
});

it('lists a Chief of Staff as a standard row, which the first icon opens', async () => {
  host({ ...thread('chief'), title: 'Chief of Staff', delegate: true, warp: 'staff' });
  host({ ...thread('worker'), title: 'Worker', parent: 'chief', warp: 'staff' });
  host({
    ...thread('review'),
    title: 'Review',
    role: { kind: 'reviewer', author: 'chief' },
    warp: 'staff',
  } as Thread);
  host({ ...thread('other'), title: 'Other' });
  localStorage.setItem('river-pilot-selected', 'other');
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () =>
    pending.complete(
      undefined,
      undefined,
      undefined,
      [{ id: 'staff', name: 'Staff', color: 5 }],
      CLOSABLE_TABLES,
      { sidebarTabs: { needsYou: true } },
    ),
  );
  // One row, in its warp, with the threads it runs; the icon is no row.
  const warp = container.querySelector('nav .warp[data-warp="staff"]')!;
  for (const id of ['chief', 'worker', 'review'])
    expect(warp.querySelector(`.thread-row[data-thread="${id}"]`)).not.toBeNull();
  expect(container.querySelectorAll('.thread-row[data-thread="chief"]')).toHaveLength(1);

  const mark = container.querySelector<HTMLButtonElement>('.sidebar-actions .chief-icon > button')!;
  expect(mark.getAttribute('aria-label')).toBe('Chief of Staff');
  // Nothing offers one to a user who has it, now or once it is gone.
  expect(document.querySelector('.chief-hint')).toBeNull();
  expect(container.querySelector('.chief-icon.hinted')).toBeNull();
  expect(localStorage.getItem('river-pilot-chief-hint')).toBe('seen');
  // No count: what waits shows on its row and the Needs you tab.
  expect(mark.textContent).toBe('');
  expect(mark.querySelector('.chief-new')).toBeNull();

  // A dot for what is new since the user last looked, whatever its priority.
  const decision = (id: string) =>
    ({
      id: id.split('@')[0],
      kind: 'decision',
      declaredKind: 'decision',
      dismissed: false,
      version: id.split('@')[1] ?? 'v1',
      title: id,
      url: 'thread:chief',
      threadId: 'chief',
      threadTitle: 'Chief of Staff',
      since: '2026-11-24T08:00:00Z',
      priority: 'p3',
    }) as NeedsHuman;
  const send = (...ids: string[]) =>
    act(async () =>
      native.listeners.get('river-pilot-needs-human')!({ payload: ids.map(decision) }),
    );
  const dot = () => mark.querySelector('.chief-new');
  // A window the user is in.
  await act(async () => window.dispatchEvent(new Event('focus')));
  // Its shortcut opens it too.
  await act(async () =>
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'c',
        code: 'KeyC',
        metaKey: true,
        shiftKey: true,
        bubbles: true,
      }),
    ),
  );
  expect(mark.getAttribute('aria-current')).toBe('page');
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-thread="other"] .thread-select')!.click(),
  );
  expect(mark.getAttribute('aria-current')).toBeNull();
  await send('a');
  expect(dot()).not.toBeNull();
  // Opening the Chief of Staff, where its decisions are, is looking at them.
  await act(async () => mark.click());
  expect(mark.getAttribute('aria-current')).toBe('page');
  expect(document.querySelector('.chief-hint')).toBeNull();
  expect(
    warp.querySelector('.thread-row[data-thread="chief"]')!.classList.contains('selected'),
  ).toBe(true);
  expect(dot()).toBeNull();
  // One that arrives while it is open is seen too.
  await send('a', 'b');
  expect(dot()).toBeNull();
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-thread="other"] .thread-select')!.click(),
  );
  await send('a', 'b', 'c');
  expect(dot()).not.toBeNull();
  // Needs you lists threads, not their decisions: it leaves them new.
  const needsTab = [...container.querySelectorAll<HTMLButtonElement>('.sidebar-focus button')].find(
    (each) => each.textContent?.startsWith('Needs you'),
  )!;
  await act(async () => needsTab.click());
  expect(dot()).not.toBeNull();
  // Back in the Chief of Staff, they are seen, and what was seen is kept.
  await act(async () => mark.click());
  expect(dot()).toBeNull();
  expect(JSON.parse(localStorage.getItem('river-pilot-seen-needs')!)).toEqual([
    'a@v1',
    'b@v1',
    'c@v1',
  ]);
  // What arrives while the window is in the background stays new until it is back, and a
  // decision reissued or changed is new again.
  await act(async () => window.dispatchEvent(new Event('blur')));
  await send('a', 'b', 'c@v2', 'e');
  expect(dot()).not.toBeNull();
  await act(async () => window.dispatchEvent(new Event('focus')));
  expect(dot()).toBeNull();
});

it('opens the Chief of Staff with its row in view, past a warp filter and a folded warp', async () => {
  host({ ...thread('chief'), title: 'Chief of Staff', delegate: true, warp: 'staff' });
  host({ ...thread('worker'), title: 'Worker', parent: 'chief', warp: 'staff' });
  host({ ...thread('elsewhere'), title: 'Elsewhere', warp: 'other' });
  localStorage.setItem('river-pilot-warp-collapsed:staff', 'true');
  sessionStorage.setItem(
    NAVIGATION_KEY,
    JSON.stringify({
      back: [],
      current: { location: { thread: 'elsewhere', warpFilter: 'other' } },
      forward: [],
    }),
  );
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () =>
    pending.complete(undefined, undefined, undefined, [
      { id: 'staff', name: 'Staff', color: 5 },
      { id: 'other', name: 'Other', color: 2 },
    ]),
  );
  const row = () => container.querySelector('nav .thread-row[data-thread="chief"]');
  expect(row()).toBeNull();
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.sidebar-actions .chief-icon > button')!.click(),
  );
  // Its row is there to rename, as the open thread's.
  expect(row()?.classList.contains('selected')).toBe(true);
  expect(container.querySelector('.sidebar-warp-filter')).toBeNull();
  expect(
    container.querySelector('nav .warp[data-warp="staff"]')!.getAttribute('data-collapsed'),
  ).toBe('false');
});

const waitingOn = (threadId: string, kind: NeedsHuman['kind'] = 'question') =>
  ({
    id: `${kind}:${threadId}`,
    kind,
    dismissed: false,
    version: 'v1',
    title: 'Which?',
    url: `thread:${threadId}`,
    threadId,
    threadTitle: threadId,
    since: '2026-11-24T08:00:00Z',
  }) as NeedsHuman;

it('marks a need seen in its own thread, and everything once the Chief of Staff opens', async () => {
  host({ ...thread('chief'), title: 'Chief of Staff', delegate: true, warp: 'staff' });
  host({ ...thread('worker'), title: 'Worker', warp: 'staff' });
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () =>
    pending.complete(undefined, undefined, undefined, [{ id: 'staff', name: 'Staff', color: 5 }]),
  );
  await act(async () => window.dispatchEvent(new Event('focus')));
  await act(async () =>
    native.listeners.get('river-pilot-needs-human')!({
      payload: [waitingOn('chief'), waitingOn('worker'), waitingOn('chief', 'pr_approval')],
    }),
  );
  const mark = container.querySelector<HTMLButtonElement>('.sidebar-actions .chief-icon > button')!;
  const dot = () => mark.querySelector('.chief-new');
  // A worker's thread shows its own question, not the rest.
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-thread="worker"] .thread-select')!.click(),
  );
  expect(dot()).not.toBeNull();
  expect(JSON.parse(localStorage.getItem('river-pilot-seen-needs')!)).toEqual([
    'question:worker@v1',
  ]);
  // The Chief of Staff, whose icon holds the dot, catches the user up on all of it.
  await act(async () => mark.click());
  expect(dot()).toBeNull();
  expect(JSON.parse(localStorage.getItem('river-pilot-seen-needs')!).sort()).toEqual([
    'pr_approval:chief@v1',
    'question:chief@v1',
    'question:worker@v1',
  ]);
});

it('marks every need seen on the Inbox page, where each shows', async () => {
  host({ ...thread('chief'), title: 'Chief of Staff', delegate: true });
  sessionStorage.setItem(
    NAVIGATION_KEY,
    JSON.stringify({
      back: [],
      current: { location: { thread: 'chief', destination: 'inbox' } },
      forward: [],
    }),
  );
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  await act(async () => window.dispatchEvent(new Event('focus')));
  await act(async () =>
    native.listeners.get('river-pilot-needs-human')!({
      payload: [waitingOn('chief'), waitingOn('chief', 'pr_approval')],
    }),
  );
  expect(container.querySelector('.sidebar-actions .chief-icon .chief-new')).toBeNull();
  expect(JSON.parse(localStorage.getItem('river-pilot-seen-needs')!)).toEqual([
    'question:chief@v1',
    'pr_approval:chief@v1',
  ]);
});

it('leaves what the Inbox filter hides unseen', async () => {
  host({ ...thread('chief'), title: 'Chief of Staff', delegate: true });
  sessionStorage.setItem(
    NAVIGATION_KEY,
    JSON.stringify({
      back: [],
      current: { location: { thread: 'chief', destination: 'inbox' } },
      forward: [],
    }),
  );
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  await act(async () => window.dispatchEvent(new Event('focus')));
  const send = (needs: NeedsHuman[]) =>
    act(async () => native.listeners.get('river-pilot-needs-human')!({ payload: needs }));
  await send([waitingOn('chief'), waitingOn('chief', 'pr_approval')]);
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.inbox-filter [data-kind="question"]')!.click(),
  );
  // A pull request that arrives while the Inbox shows only questions is not drawn: it stays new.
  await send([
    waitingOn('chief'),
    waitingOn('chief', 'pr_approval'),
    { ...waitingOn('chief', 'pr_approval'), id: 'pr_approval:later' },
  ]);
  expect(container.querySelector('.sidebar-actions .chief-icon .chief-new')).not.toBeNull();
  expect(JSON.parse(localStorage.getItem('river-pilot-seen-needs')!)).not.toContain(
    'pr_approval:later@v1',
  );
  await act(async () =>
    container
      .querySelector<HTMLButtonElement>('.inbox-filter button[aria-pressed="false"]')!
      .click(),
  );
  expect(JSON.parse(localStorage.getItem('river-pilot-seen-needs')!)).toContain(
    'pr_approval:later@v1',
  );
});

/** Renames the open thread from the menu bar, through the dialog, and returns the title sent. */
async function renameFromMenuBar(title: string) {
  // jsdom has no modal dialogs.
  HTMLDialogElement.prototype.showModal ??= vi.fn();
  HTMLDialogElement.prototype.close ??= vi.fn();
  await act(async () => native.listeners.get('river-pilot-thread-action')!({ payload: 'rename' }));
  const field = document.querySelector<HTMLInputElement>('.rename-dialog input');
  expect(field?.value).toBe('Chief of Staff');
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(field, title);
    field!.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () =>
    document.querySelector<HTMLFormElement>('.rename-dialog form')!.requestSubmit(),
  );
  expect(document.querySelector('.rename-dialog')).toBeNull();
}

const titled = (title: string) =>
  vi
    .mocked(appAction)
    .mock.calls.some(
      ([action]) =>
        (action as { action?: string; title?: string }).action === 'set_title' &&
        (action as { title?: string }).title === title,
    ) || native.invoke.mock.calls.some(([, args]) => JSON.stringify(args ?? {}).includes(title));

it('renames a thread whose row a closed Backlog hides in a dialog, from the menu bar', async () => {
  host({ ...thread('chief'), title: 'Chief of Staff', delegate: true, placement: 'backlog' });
  localStorage.setItem('river-pilot-selected', 'chief');
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  expect(container.querySelector('.thread-row[data-thread="chief"]')).toBeNull();
  await renameFromMenuBar('Staff lead');
  expect(titled('Staff lead')).toBe(true);
});

it('renames a thread in a split in a dialog, from the menu bar', async () => {
  host({ ...thread('chief'), title: 'Chief of Staff', delegate: true });
  host({ ...thread('lead'), title: 'Lead' });
  localStorage.setItem('river-pilot-selected', 'chief');
  localStorage.setItem(
    'river-pilot-split',
    JSON.stringify({ left: 'lead', right: 'chief', ratio: 0.5, focus: 'right' }),
  );
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  // The split's row holds pills, and the Chief's own row is a placeholder: neither has a field.
  expect(container.querySelector('[data-pill-thread="chief"]')).not.toBeNull();
  await renameFromMenuBar('Staff lead');
  expect(titled('Staff lead')).toBe(true);
  expect(container.querySelector('input.rename')).toBeNull();
});

it('renames from the menu bar in a dialog even while the row is on screen', async () => {
  host({ ...thread('chief'), title: 'Chief of Staff', delegate: true });
  localStorage.setItem('river-pilot-selected', 'chief');
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  // A collapsed warp or a hidden sidebar can keep a row mounted out of sight: the menu bar never
  // relies on it.
  expect(container.querySelector('nav .thread-row[data-thread="chief"]')).not.toBeNull();
  await renameFromMenuBar('Staff lead');
  expect(titled('Staff lead')).toBe(true);
  expect(container.querySelector('input.rename')).toBeNull();
});

it('renames in the row from its own menu', async () => {
  host({ ...thread('chief'), title: 'Chief of Staff', delegate: true });
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  const row = container.querySelector('nav .thread-row[data-thread="chief"]')!;
  await act(async () =>
    row.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, clientX: 10, clientY: 10 })),
  );
  const rename = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(
    (item) => item.textContent?.startsWith('Rename'),
  )!;
  await act(async () => rename.click());
  expect(row.querySelector<HTMLInputElement>('input.rename')?.value).toBe('Chief of Staff');
  expect(document.querySelector('.rename-dialog')).toBeNull();
});

it('starts one Chief of Staff however often its shortcut is pressed while one starts', async () => {
  const created: string[] = [];
  let answer: () => void = () => {};
  vi.mocked(workflow).mockImplementation(async (id: string, kind: string) => {
    if (kind === 'projects' || kind === 'worktrees' || kind === 'import_candidates') return [];
    if (kind !== 'create') return { prs: [] };
    created.push(id);
    // The host is slow to answer.
    await new Promise<void>((resolve) => (answer = resolve));
    return host({ ...thread(id), title: 'New thread' });
  });
  vi.mocked(appAction).mockImplementation(async () => ({}));
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  const press = () =>
    act(async () =>
      window.dispatchEvent(
        new KeyboardEvent('keydown', {
          key: 'c',
          code: 'KeyC',
          metaKey: true,
          shiftKey: true,
          bubbles: true,
        }),
      ),
    );
  await press();
  await vi.waitFor(() => expect(created).toHaveLength(1));
  await press();
  await press();
  await act(async () => answer());
  await act(async () => {});
  expect(created).toHaveLength(1);
});

it('starts a Chief of Staff only once the host has it acting for the user, and keeps the setup if not', async () => {
  const created: string[] = [];
  vi.mocked(workflow).mockImplementation(async (id: string, kind: string) => {
    if (kind === 'projects' || kind === 'worktrees' || kind === 'import_candidates') return [];
    if (kind !== 'create') return { prs: [] };
    created.push(id);
    return host({ ...thread(id), title: 'New thread' });
  });
  // The host refuses the delegation.
  vi.mocked(appAction).mockImplementation(async (action) => {
    if (action.action === 'set_delegate') throw new Error('refused');
    return {};
  });
  const pending = startup();
  await act(async () => root.render(<App />));
  await act(async () => pending.complete());
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.sidebar-actions .chief-icon > button')!.click(),
  );
  await vi.waitFor(() => expect(created).toHaveLength(1));
  await vi.waitFor(() =>
    expect(appAction).toHaveBeenCalledWith({
      action: 'set_delegate',
      id: created[0],
      delegate: true,
    }),
  );
  // Nothing was sent: the setup message waits as the new thread's draft.
  await vi.waitFor(() => expect(cachedComposerDraft(created[0])?.text).toBe('/chief-of-staff'));
  expect(
    native.invoke.mock.calls.some(
      ([command, args]) =>
        command === 'compose_send' ||
        (command === 'act' && (args?.action as { action?: string })?.action === 'send'),
    ),
  ).toBe(false);
});

const firstSends = () => native.invoke.mock.calls.filter(([command]) => command === 'compose_send');

async function startWithModel(
  model: string,
  answer: () => Availability | Promise<Availability>,
  {
    linked = false,
    legacy = false,
    pin = '',
    manual = false,
    peerPin = false,
    route = 'openai',
    noProviders = false,
    message = '',
    hello = Promise.resolve(),
  } = {},
  creation?: Promise<void>,
) {
  const pending = startup();
  const capabilities = legacy ? [] : ['model_availability', 'host_models'];
  vi.mocked(backend).mockImplementation(async (method, params) => {
    if (method === 'attach') {
      await hello;
      return { state: 'connected', daemon: { capabilities } };
    }
    if (method === 'hosts')
      return {
        self: { id: 'self', name: 'ada-mbp' },
        hosts: [
          {
            id: 'vm',
            name: 'vm-ada',
            state: 'connected',
            data: 'up',
            daemon: {
              capabilities: peerPin
                ? ['model_availability', 'pinned_provider']
                : ['model_availability'],
            },
          },
        ],
        config: {
          defaultHost: linked ? 'vm-ada' : '',
          hosts: [{ name: 'vm-ada', workspace: '/home/ada', command: [] }],
        },
      };
    if (method === 'provider_presets') return [];
    if (method === 'models')
      return { models: pin ? [{ id: pin }, { id: 'openai/replacement' }] : [], errors: [] };
    if (method === 'model_route' && pin) {
      if (!route) throw new Error('Unable to resolve provider');
      return { provider: route, model: route === 'openai' ? 'shared' : pin };
    }
    if (method === 'model_availability') {
      const request = params as { model: string; host?: string };
      return request.model === model && request.host === (linked ? 'vm' : undefined)
        ? answer()
        : { available: true };
    }
    return { docs: [], skills: [], invalidSkills: [] };
  });
  vi.mocked(workflow).mockImplementation(async (id, kind) => {
    if (kind !== 'create') return { prs: [] };
    if (creation) await creation;
    return host({ ...thread(id), host: linked ? 'vm' : 'self', model });
  });
  vi.mocked(appAction).mockImplementation(async (action) => {
    if (action.action !== 'set_delegate') return {};
    const created = hosted.find((t) => t.id === action.id)!;
    const updated = { ...created, delegate: true };
    hosted[hosted.indexOf(created)] = updated;
    emit({ kind: 'thread', threadId: updated.id, thread: updated });
    return updated;
  });
  await act(async () => root.render(<App />));
  await act(async () =>
    pending.complete(undefined, undefined, [], [], undefined, {
      defaultModel: pin || (linked ? 'here/other' : model),
      defaultModelExplicit: !!pin,
      providers: noProviders ? [] : defaultConfig.providers,
    }),
  );
  const prompt = container.querySelector('.setup-prompt');
  if (prompt) {
    // Fail here, not downstream, if the prompt's dismiss control changes.
    const dismiss = prompt.querySelector<HTMLButtonElement>('button[aria-label="Not now"]');
    expect(dismiss).not.toBeNull();
    await act(async () => dismiss!.click());
  }
  if (manual) {
    await act(async () => {
      pressNewThread();
    });
  } else if (message) {
    const box = container.querySelector<HTMLTextAreaElement>('.new-thread-bar textarea')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
        box,
        message,
      );
      box.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => box.form!.requestSubmit());
  } else {
    await act(async () => {
      pressChief();
    });
    await act(() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve())));
  }
  expect(createsOf()).toHaveLength(1);
  const id = createsOf()[0][0];
  if (!message && !manual && !creation)
    expect(appAction).toHaveBeenCalledWith({ action: 'set_delegate', id, delegate: true });
  return id;
}

it('keeps a normal first message in its own thread when there are no providers', async () => {
  const message = 'Review the changes';
  const id = await startWithModel('unserved', () => ({ available: false }), {
    noProviders: true,
    message,
  });
  expect(container.querySelector('.setup-prompt')).not.toBeNull();
  expect(cachedComposerDraft(id)?.text).toBe(message);
  expect(firstSends()).toHaveLength(0);
  expect(appAction).not.toHaveBeenCalledWith(expect.objectContaining({ action: 'set_delegate' }));
});

it('keeps an unavailable Chief pin, then sends once only on explicit replacement', async () => {
  const id = await startWithModel('account/old', () => ({
    available: false,
    default: 'other/current',
  }));
  const notice = container.querySelector('.model-unavailable-notice');
  expect(notice?.getAttribute('data-thread')).toBe(id);
  expect(notice?.textContent).toContain('Choose model');
  expect(cachedComposerDraft(id)?.text).toBe('/chief-of-staff');
  await act(async () => {
    pressChief();
  });
  expect(createsOf()).toHaveLength(1);
  expect(firstSends()).toHaveLength(0);
  expect(appAction).not.toHaveBeenCalledWith(expect.objectContaining({ action: 'set_model' }));
  await act(async () => notice!.querySelector<HTMLButtonElement>('button[title]')!.click());
  expect(appAction).toHaveBeenCalledWith(
    expect.objectContaining({ action: 'set_model', id, model: 'other/current' }),
  );
  expect(firstSends()).toHaveLength(1);
  expect(firstSends()[0][1]?.message).toMatchObject({ threadId: id, prompt: '/chief-of-staff' });
});

it.each(['', 'Newer draft'])(
  'does not copy an earlier provisional send into the held Chief prompt (edit: %s)',
  async (edit) => {
    const creation = deferred<void>();
    const saved = deferred<boolean>();
    const id = await startWithModel(
      'account/held',
      () => ({ available: false, default: 'other/current' }),
      {},
      creation.promise,
    );
    const invoke = native.invoke.getMockImplementation()!;
    native.invoke.mockImplementation((command, args) =>
      command === 'compose_send' ? saved.promise : invoke(command, args),
    );
    await act(async () =>
      container.querySelector<HTMLButtonElement>(`[data-thread="${id}"] .thread-select`)!.click(),
    );
    const box = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
        box,
        'Follow up',
      );
      box.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => container.querySelector<HTMLButtonElement>('.composer .send')!.click());
    expect(firstSends()).toHaveLength(0);
    expect(container.querySelector('.messages')?.textContent).toContain('Follow up');
    await act(async () => creation.resolve());
    expect(firstSends()).toHaveLength(1);
    expect(firstSends()[0][1]?.message).toMatchObject({ threadId: id, prompt: 'Follow up' });
    if (edit) await act(async () => seedComposerDraft(id, { text: edit, attachments: [] }));
    await act(async () => saved.resolve(true));
    expect(appAction).toHaveBeenCalledWith({ action: 'set_delegate', id, delegate: true });
    const prompt = edit ? `/chief-of-staff\n${edit}` : '/chief-of-staff';
    expect(cachedComposerDraft(id)?.text).toBe(prompt);
    expect(firstSends()).toHaveLength(1);
    const notice = container.querySelector('.model-unavailable-notice');
    expect(notice?.getAttribute('data-thread')).toBe(id);
    await act(async () => notice!.querySelector<HTMLButtonElement>('button[title]')!.click());
    expect(firstSends()).toHaveLength(2);
    expect(firstSends()[1][1]?.message).toMatchObject({ threadId: id, prompt });
  },
);

it('holds a signed-out Chief through a sign-in without replaying its draft', async () => {
  let signedIn = false;
  const id = await startWithModel('account/code', () =>
    signedIn ? { available: true } : { available: false, waiting: ['Account'] },
  );
  expect(container.querySelector('.setup-prompt')).not.toBeNull();
  signedIn = true;
  await act(async () =>
    native.listeners.get('river-pilot-sign-in')!({ payload: { account: 'account' } }),
  );
  expect(container.querySelector('.setup-prompt')).toBeNull();
  expect(cachedComposerDraft(id)?.text).toBe('/chief-of-staff');
  expect(firstSends()).toHaveLength(0);
});

it('holds a first message before hello and does not replay it when the daemon answers', async () => {
  const hello = deferred<void>();
  const message = 'Check this project';
  const id = await startWithModel('here/pin', () => ({ available: true }), {
    message,
    hello: hello.promise,
  });
  expect(firstSends()).toHaveLength(0);
  expect(cachedComposerDraft(id)?.text).toBe(message);
  await act(async () => hello.resolve());
  expect(backend).toHaveBeenCalledWith('model_availability', { model: 'here/pin' });
  expect(firstSends()).toHaveLength(0);
  expect(cachedComposerDraft(id)?.text).toBe(message);
});

it.each(['creation', 'model check'])(
  'holds a Chief when its owner disconnects during %s',
  async (phase) => {
    const creation = deferred<void>();
    const check = deferred<Availability>();
    const id = await startWithModel(
      'there/slow',
      () => check.promise,
      { linked: true },
      creation.promise,
    );
    if (phase === 'model check') {
      await act(async () => creation.resolve());
      expect(backend).toHaveBeenCalledWith('model_availability', {
        model: 'there/slow',
        host: 'vm',
      });
    }
    const connected = hostsSnapshot();
    await act(async () => setHostsForTest({ ...connected, hosts: [] }));
    if (phase === 'creation') await act(async () => creation.resolve());
    await act(async () => check.resolve({ available: true }));
    expect(appAction).toHaveBeenCalledWith({ action: 'set_delegate', id, delegate: true });
    expect(cachedComposerDraft(id)?.text).toBe('/chief-of-staff');
    expect(firstSends()).toHaveLength(0);
    await act(async () => setHostsForTest(connected));
    expect(firstSends()).toHaveLength(0);
  },
);

it('still sends locally after an older daemon confirms an empty capability list', async () => {
  const id = await startWithModel('legacy/local', () => ({ available: false }), { legacy: true });
  expect(backend).not.toHaveBeenCalledWith('model_availability', expect.anything());
  expect(firstSends()).toHaveLength(1);
  expect(cachedComposerDraft(id)?.text).toBe('');
});

it.each([
  { defaultModelExplicit: true, peerPin: true },
  { defaultModelExplicit: true, peerPin: false },
  { defaultModelExplicit: undefined, peerPin: true },
])(
  'quick creation keeps a saved provider (local flag $defaultModelExplicit, peer pin $peerPin)',
  async ({ defaultModelExplicit, peerPin }) => {
    creatingQuietly();
    const pending = startup();
    withPeer(() => []);
    await act(async () => root.render(<App />));
    const defaultModel = 'openai/vendor/model';
    await act(async () =>
      pending.complete(undefined, undefined, [], [], undefined, {
        defaultModel,
        defaultModelExplicit,
        defaultEffort: 'medium',
      }),
    );
    const hosts = hostsSnapshot();
    const capabilities = peerPin ? ['pinned_provider'] : [];
    await act(async () =>
      setHostsForTest({
        ...hosts,
        hosts: hosts.hosts.map((link) => ({ ...link, daemon: { capabilities } })),
        config: { ...hosts.config, defaultHost: 'vm-ada' },
      }),
    );
    vi.mocked(backend).mockResolvedValue({ models: [{ id: defaultModel }], errors: [] });
    await act(async () => {
      pressNewThread();
    });
    const input = createsOf()[0][2];
    expect(input).toMatchObject({ host: 'vm-ada', model: defaultModel, effort: 'medium' });
    if (defaultModelExplicit && peerPin) expect(input).toHaveProperty('pinnedProvider', true);
    else {
      expect(backend).toHaveBeenCalledWith('models', { host: 'vm' });
      expect(input).not.toHaveProperty('pinnedProvider');
    }
  },
);

it.each(['typed', 'recovered'])(
  'checks a %s first message after a legacy owner confirmed creation',
  async (source) => {
    const pin = 'openai/shared';
    const id = await startWithModel(pin, () => ({ available: null }), {
      linked: true,
      manual: true,
      pin,
      route: 'gateway',
    });
    await act(async () =>
      emit({ kind: 'thread', threadId: id, thread: hosted.find((t) => t.id === id)! }),
    );
    await act(async () =>
      container.querySelector<HTMLButtonElement>(`[data-thread="${id}"] .thread-select`)!.click(),
    );
    if (source === 'recovered') {
      await act(async () => seedComposerDraft(id, { text: 'Follow up', attachments: [] }));
    } else {
      const box = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
          box,
          'Follow up',
        );
        box.dispatchEvent(new Event('input', { bubbles: true }));
      });
    }
    expect(cachedComposerDraft(id)?.text).toBe('Follow up');
    expect(cachedComposerDraft(id)?.firstRoute?.pin).toBe(pin);
    for (let attempt = 0; attempt < 2; attempt++) {
      await act(async () => container.querySelector<HTMLButtonElement>('.composer .send')!.click());
      expect(firstSends()).toHaveLength(0);
      expect(cachedComposerDraft(id)?.text).toBe('Follow up');
      expect(container.querySelector('.composer [role="alert"]')).not.toBeNull();
    }
  },
);

it('keeps the same Chief and its draft when a linked owner cannot confirm the provider', async () => {
  const pin = 'openai/shared';
  const id = await startWithModel(pin, () => ({ available: null }), {
    linked: true,
    pin,
    route: 'gateway',
  });
  await act(async () => {
    pressChief();
  });
  expect(createsOf()).toHaveLength(1);
  expect(firstSends()).toHaveLength(0);
  expect(cachedComposerDraft(id)?.text).toBe('/chief-of-staff');
});

it('allows a held first message after the model palette confirms a replacement', async ({
  onTestFinished,
}) => {
  HTMLElement.prototype.scrollIntoView = vi.fn();
  onTestFinished(() => {
    Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView');
  });
  const pin = 'openai/shared';
  const id = await startWithModel(pin, () => ({ available: null }), {
    linked: true,
    pin,
    route: 'gateway',
  });
  expect(cachedComposerDraft(id)?.firstRoute?.held).toBe(true);
  await act(async () => container.querySelector<HTMLButtonElement>('.model-button')!.click());
  const option = [...container.querySelectorAll<HTMLElement>('.palette [role="option"]')].find(
    (row) => row.textContent?.includes('replacement'),
  );
  const selection = deferred<void>();
  vi.mocked(appAction).mockReturnValueOnce(selection.promise);
  await act(async () => option!.click());
  expect(appAction).toHaveBeenCalledWith(
    expect.objectContaining({ action: 'set_model', id, model: 'openai/replacement' }),
  );
  expect(cachedComposerDraft(id)?.firstRoute?.held).toBe(true);
  await act(async () => selection.resolve());
  expect(firstSends()).toHaveLength(0);
  expect(cachedComposerDraft(id)?.firstRoute).toBeUndefined();
  await act(async () => container.querySelector<HTMLButtonElement>('.composer .send')!.click());
  expect(firstSends()).toHaveLength(1);
});

it('releases a linked Chief prompt only after an explicit replacement succeeds', async () => {
  const pin = 'openai/shared';
  const id = await startWithModel(pin, () => ({ available: false, default: 'other/current' }), {
    linked: true,
    pin,
    route: 'gateway',
  });
  expect(firstSends()).toHaveLength(0);
  expect(cachedComposerDraft(id)?.firstRoute?.pin).toBe(pin);
  const choose = container.querySelector<HTMLButtonElement>(
    '.model-unavailable-notice button[title]',
  );
  await act(async () => choose!.click());
  expect(appAction).toHaveBeenCalledWith(
    expect.objectContaining({ action: 'set_model', id, model: 'other/current' }),
  );
  expect(firstSends()).toHaveLength(1);
  expect(firstSends()[0][1]?.message).toMatchObject({ threadId: id, prompt: '/chief-of-staff' });
  expect(cachedComposerDraft(id)?.firstRoute).toBeUndefined();
});

it.each(['other/openai/shared', 'openai/shared'])(
  'withdraws a waiting send when the early row says %s but another provider routes it',
  async (model) => {
    const creation = deferred<void>();
    const id = await startWithModel(
      model,
      () => ({ available: true }),
      {
        linked: true,
        pin: 'openai/shared',
        route: 'gateway',
        message: 'Start a task',
      },
      creation.promise,
    );
    await act(async () =>
      container.querySelector<HTMLButtonElement>(`[data-thread="${id}"] .thread-select`)!.click(),
    );
    const box = container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
        box,
        'Follow up',
      );
      box.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => container.querySelector<HTMLButtonElement>('.composer .send')!.click());
    expect(container.querySelector('.messages')?.textContent).toContain('Follow up');
    await act(async () =>
      emit({ kind: 'thread', threadId: id, thread: { ...thread(id), host: 'vm', model } }),
    );
    await act(async () => creation.resolve());
    expect(firstSends()).toHaveLength(0);
    expect(cachedComposerDraft(id)?.text).toContain('Follow up');
    expect(container.querySelector('.composer [role="alert"]')).not.toBeNull();
  },
);

it.each([true, false])(
  'keeps the draft if a saved provider was removed locally (peer pin: %s)',
  async (peerPin) => {
    const pin = 'openai/shared';
    const message = 'Start a task';
    const id = await startWithModel(pin, () => ({ available: null }), {
      linked: true,
      noProviders: true,
      peerPin,
      pin,
      route: 'gateway',
      message,
    });
    expect(firstSends()).toHaveLength(0);
    if (peerPin) expect(createsOf()[0][2]).toHaveProperty('pinnedProvider', true);
    else expect(createsOf()[0][2]).not.toHaveProperty('pinnedProvider');
    expect(cachedComposerDraft(id)).toMatchObject({
      text: message,
      firstRoute: { pin, held: true },
    });
  },
);

it.each(['openai', 'gateway', ''])(
  'checks the actual route (%s) when a legacy reply keeps the requested ID',
  async (route) => {
    const pin = 'openai/shared';
    const message = 'Start a task';
    const id = await startWithModel(pin, () => ({ available: null }), {
      linked: true,
      pin,
      route,
      message,
    });
    expect(firstSends()).toHaveLength(route === 'openai' ? 1 : 0);
    expect(cachedComposerDraft(id)?.text).toBe(route === 'openai' ? '' : message);
    expect(cachedComposerDraft(id)?.firstRoute?.held).toBe(route === 'openai' ? undefined : true);
    expect(backend).toHaveBeenCalledWith('model_route', { host: 'vm', model: pin });
  },
);

it('holds the first message if a legacy owner changes providers after listing', async () => {
  const pin = 'openai/shared';
  const message = 'Start a task';
  const id = await startWithModel('gateway/openai/shared', () => ({ available: true }), {
    linked: true,
    pin,
    message,
  });
  expect(createsOf()[0][2]).toMatchObject({ model: pin });
  expect(firstSends()).toHaveLength(0);
  expect(cachedComposerDraft(id)?.text).toBe(message);
});

it('checks the linked host’s confirmed model instead of the local default', async () => {
  const id = await startWithModel('there/pin', () => ({ available: false }), { linked: true });
  expect(createsOf()[0][2]).not.toHaveProperty('model');
  expect(backend).toHaveBeenCalledWith('model_availability', { model: 'there/pin', host: 'vm' });
  expect(cachedComposerDraft(id)?.text).toBe('/chief-of-staff');
  expect(firstSends()).toHaveLength(0);
});

it('does not queue another send while the Chief waits for a model check', async () => {
  const gate = deferred<Availability>();
  const id = await startWithModel('custom/offline', () => gate.promise);
  await act(async () => container.querySelector<HTMLButtonElement>('.composer .send')!.click());
  await act(async () => gate.resolve({ available: false }));
  expect(firstSends()).toHaveLength(0);
  expect(cachedComposerDraft(id)?.text).toBe('/chief-of-staff');
});

it.each([true, null])(
  'starts once after slow discovery of a custom model (available %s)',
  async (available) => {
    const gate = deferred<Availability>();
    const id = await startWithModel('custom/coder', () => gate.promise);
    expect(firstSends()).toHaveLength(0);
    expect(cachedComposerDraft(id)?.text).toBe('/chief-of-staff');
    await act(async () => container.querySelector<HTMLButtonElement>('.composer .send')!.click());
    await act(async () => gate.resolve({ available }));
    expect(firstSends()).toHaveLength(1);
    expect(firstSends()[0][1]?.message).toMatchObject({ threadId: id, prompt: '/chief-of-staff' });
    expect(cachedComposerDraft(id)?.text).toBe('');
  },
);

it.each([false, true])(
  'an older daemon knows only its own empty provider list (linked %s)',
  async (linked) => {
    const id = await startWithModel('legacy/choice', () => ({ available: false }), {
      linked,
      legacy: true,
      noProviders: true,
    });
    expect(backend).not.toHaveBeenCalledWith('model_availability', expect.anything());
    expect(firstSends()).toHaveLength(linked ? 1 : 0);
    expect(cachedComposerDraft(id)?.text).toBe(linked ? '' : '/chief-of-staff');
    expect(!!container.querySelector('.setup-prompt')).toBe(!linked);
  },
);

it('defaults missing providers from an older daemon without fabricating optional capabilities', async () => {
  const olderConfig: Record<string, unknown> = {
    ...defaultConfig,
    defaultWorkspace: '/tmp/project',
  };
  delete olderConfig.providers;
  delete olderConfig.chat;
  delete olderConfig.chatDirection;
  delete olderConfig.chatTables;
  delete olderConfig.titleBar;
  delete olderConfig.sidebarTabs;
  delete olderConfig.signIns;

  const pending = startup();
  const providerThread = { ...thread('selected'), model: 'openai/gpt-5' };
  await act(async () => root.render(<App />));
  await act(async () => {
    pending.rows.resolve({
      entries: [
        rowEntry('threads', providerThread.id, providerThread.id, {
          id: providerThread.id,
          body: providerThread,
        }),
      ],
      through: 1,
    });
    pending.snapshot.resolve({
      warps: [],
      welcome: { dismissed: true, startedWithThreads: true },
      config: olderConfig,
      configPath: '/tmp/config.toml',
      home: '/tmp',
      project: null,
      launchThreads: null,
      error: null,
    });
  });

  // App renders cleanly without tripping RenderFailure when providers is absent.
  expect(container.querySelector('.render-failure')).toBeNull();

  // Open Settings and verify App preserved absent optional capability fields while filling providers.
  settingsConfigs.length = 0;
  await act(async () => {
    native.listeners.get('river-pilot-open-settings')!({ payload: null });
  });
  expect(settingsConfigs.length).toBeGreaterThan(0);
  const ingested = settingsConfigs.at(-1)!;
  expect(ingested.providers).toEqual(defaultConfig.providers);
  expect('chat' in ingested).toBe(false);
  expect('chatDirection' in ingested).toBe(false);
  expect('chatTables' in ingested).toBe(false);
  expect('titleBar' in ingested).toBe(false);
  expect('sidebarTabs' in ingested).toBe(false);
  expect('signIns' in ingested).toBe(false);
  expect(backendFor(ingested, 'openai/gpt-5').host).toBe(
    new URL(defaultConfig.providers[0].baseUrl).host,
  );
});
