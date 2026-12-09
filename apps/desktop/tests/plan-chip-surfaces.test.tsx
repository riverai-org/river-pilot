// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { act as appAction, backend, workflow } from '../src/api';
import { createNavigation, NAVIGATION_KEY } from '../src/navigation';
import { defaultConfig, type PlanSummary, type Thread } from '../src/types';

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
// A destination page and the workspace pane each show one message naming the plan, inside
// whatever providers the window puts around them.
const PLAN = '655030ad-1111-4222-8333-444455556666';
vi.mock('../src/RecordPane', async () => {
  const { Markdown } = await import('../src/Markdown');
  return {
    RecordPane: () => (
      <aside className="workspace-message">
        <Markdown text="Plan 655030ad." breaks />
      </aside>
    ),
  };
});
vi.mock('../src/DestinationPage', async (original) => {
  const { Markdown } = await import('../src/Markdown');
  return {
    ...(await original<typeof import('../src/DestinationPage')>()),
    DestinationPage: () => (
      <section className="destination-message">
        <Markdown text="Plan 655030ad." breaks />
      </section>
    ),
  };
});
vi.mock('../src/Activity', () => ({ Activity: () => null }));
vi.mock('../src/StatusBoard', () => ({ StatusBoard: () => null }));
vi.mock('../src/PullRequestsPage', () => ({ PullRequestsPage: () => null }));
vi.mock('../src/OrphanDrafts', () => ({ OrphanDrafts: () => null }));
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

function thread(id: string, extra: Partial<Thread> = {}): Thread {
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
    ...extra,
  };
}

const plan: PlanSummary = {
  id: PLAN,
  threadId: 'owner',
  kind: 'plan',
  title: 'Plan chips',
  summary: '',
  revision: 2,
  builtRevision: 2,
  buildRequest: 'build-1',
  at: '2026-11-20T12:00:00Z',
};

async function start(owner: Partial<Thread>) {
  const threads = [thread('home'), thread('owner', owner)];
  vi.mocked(appAction).mockImplementation(() => new Promise(() => {}));
  vi.mocked(workflow).mockImplementation(async (_thread, operation) =>
    operation === 'plans' ? { plans: [plan] } : { prs: [] },
  );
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
  await vi.waitFor(() => expect(container.querySelector('[data-thread="owner"]')).not.toBeNull());
}

const chip = (surface: string) =>
  container.querySelector<HTMLButtonElement>(`.${surface} [data-link-kind="plan"]`);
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
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  Element.prototype.scrollIntoView = vi.fn();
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

it('opens the plan in its owner thread from a chip on a destination page', async () => {
  await start({});
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.destinations [data-destination="prs"]')!.click(),
  );
  await vi.waitFor(() => expect(chip('destination-message')?.disabled).toBe(false));
  await act(async () => chip('destination-message')!.click());
  expect(location()).toMatchObject({
    thread: 'owner',
    document: { id: `plan:${PLAN}`, kind: 'plan', threadId: 'owner', artifactId: PLAN },
  });
  expect(location().destination).toBeUndefined();
  expect(container.querySelector('.destination-message')).toBeNull();
});

it("shows Building in the workspace pane while the owner works on the plan's Build request", async () => {
  await start({ status: 'running', requestId: 'build-1' });
  await vi.waitFor(() => expect(chip('workspace-message')?.textContent).toBe('Plan chipsBuilding'));
  expect(chip('workspace-message')!.disabled).toBe(false);
});
