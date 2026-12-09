// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { act as appAction, backend, workflow } from '../src/api';
import { KeyConfig } from '../src/keys';
import { LinkContextMenu, type LinkMenuTarget } from '../src/LinkContextMenu';
import { Settings } from '../src/Settings';
import { defaultConfig, type Config, type Thread } from '../src/types';
import type { Updates } from '../src/UpdateControls';
import { OPEN_WORKSPACE_BROWSER, type WorkspaceBrowserRequest } from '../src/workspace';

// Where a web link the user opens goes: a browser tab beside the chat, as by default, or the
// default browser once Settings says so (`webLinks.defaultBrowser`, `web-links.toml`). Only the
// window's boundary is replaced: a tab is the window's own event to the workspace pane, and
// the default browser is the host's `browser_open_external`, which checks the address first.
const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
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
vi.mock('@tauri-apps/plugin-opener', () => ({
  openUrl: vi.fn(async () => {}),
  revealItemInDir: vi.fn(async () => {}),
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
// The workspace pane shows one message with a web link in it, inside whatever providers the
// window puts around it, as a plan or a preview would. Another thread wrote it, not the one
// the window has selected, as on a Needs-you card or in a split view's other pane.
vi.mock('../src/RecordPane', async () => {
  const { Markdown } = await import('../src/Markdown');
  return {
    RecordPane: () => (
      <aside className="workspace-message">
        <Markdown text="[Tokio](https://docs.rs/tokio)" threadId="writer" breaks />
      </aside>
    ),
  };
});
vi.mock('../src/Activity', () => ({ Activity: () => null }));
vi.mock('../src/StatusBoard', () => ({ StatusBoard: () => null }));
vi.mock('../src/PullRequestsPage', () => ({ PullRequestsPage: () => null }));
vi.mock('../src/OrphanDrafts', () => ({ OrphanDrafts: () => null }));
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
vi.mock('../src/WorkingFolder', () => ({ WorkingFolder: () => null }));
vi.mock('../src/EditorFontSetting', () => ({ EditorFontSetting: () => null }));
vi.mock('../src/WorktreeSettings', () => ({ WorktreeSettings: () => null }));
vi.mock('../src/PhoneSettings', () => ({ PhoneSettings: () => null }));
vi.mock('../src/HostsSettings', () => ({ HostsSettings: () => null }));

const URL = 'https://docs.rs/tokio';
const FORGE = 'https://github.com/acme/pilot/blob/main/src/main.rs';

let container: HTMLDivElement;
let root: Root;
/** The addresses the window asked the workspace pane to open as browser tabs. */
let tabs: string[];
const heardTab = (event: Event) =>
  tabs.push((event as CustomEvent<WorkspaceBrowserRequest>).detail.url);
/** The addresses the window handed the host for the default browser. */
const external = () =>
  native.invoke.mock.calls
    .filter(([command]) => command === 'browser_open_external')
    .map(([, args]) => args?.url);
/** Whether the host takes an address for the default browser (`validate_open_url`). */
let refuse: string | undefined;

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

/** What the host answers the window, whose settings are `config`. */
function host(config: Config) {
  const threads = [thread('home')];
  return async (command: string, args?: Record<string, unknown>) => {
    if (command === 'browser_open_external') {
      if (refuse) throw new Error(refuse);
      return;
    }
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
        config: { ...config, defaultWorkspace: '/tmp/project' },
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
        'set_thread_menu',
      ].includes(command)
    )
      return;
    if (command === 'attach_host') return '';
    if (command === 'usage_state') return { epoch: 1, reporting: false, pending: false, host: '' };
    if (command === 'app_notices') return [];
    if (command === 'user_themes') return { folder: '/tmp/themes', files: [] };
    if (command === 'take_notification_target' || command === 'take_link') return null;
    throw new Error(`Unexpected IPC command: ${command}`);
  };
}

/** The window as it starts against a host whose settings are `config`. */
async function start(config: Config) {
  vi.mocked(appAction).mockImplementation(async () => ({}));
  vi.mocked(workflow).mockImplementation(async () => ({ prs: [] }));
  native.invoke.mockImplementation(host(config));
  await act(async () => root.render(<App />));
  await vi.waitFor(() =>
    expect(container.querySelector('.workspace-message a.web-link')).not.toBeNull(),
  );
}

/** What the host's settings say after a change: the event every window hears. */
async function hostSays(config: Config) {
  await act(async () => native.listeners.get('river-pilot-config')!({ payload: config }));
}

async function clickLink() {
  await act(async () =>
    container.querySelector<HTMLAnchorElement>('.workspace-message a.web-link')!.click(),
  );
}

const on: Config = { ...defaultConfig, webLinks: { defaultBrowser: true } };

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  document.documentElement.dataset.mac = '';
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
  // Every test starts from its own host, so each runs as it does alone.
  native.invoke.mockImplementation(host(defaultConfig));
  vi.mocked(appAction).mockImplementation(async () => ({}));
  tabs = [];
  refuse = undefined;
  window.addEventListener(OPEN_WORKSPACE_BROWSER, heardTab);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  window.removeEventListener(OPEN_WORKSPACE_BROWSER, heardTab);
  delete document.documentElement.dataset.mac;
  native.listeners.clear();
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('opens a clicked web link in a browser tab until Settings sends it to the default browser, at once', async () => {
  await start(defaultConfig);
  await clickLink();
  expect(tabs).toEqual([URL]);
  expect(external()).toEqual([]);

  // The host saved the choice: the next click goes to the default browser, with no restart.
  await hostSays(on);
  await clickLink();
  expect(external()).toEqual([URL]);
  expect(tabs).toEqual([URL]);

  // And back.
  await hostSays({ ...defaultConfig, webLinks: { defaultBrowser: false } });
  await clickLink();
  expect(tabs).toEqual([URL, URL]);
  expect(external()).toEqual([URL]);
});

it('keeps a browser tab for a host from before the setting', async () => {
  await start({ ...defaultConfig, webLinks: undefined });
  await clickLink();
  expect(tabs).toEqual([URL]);
  expect(external()).toEqual([]);
});

it('reads the saved choice as the window starts again', async () => {
  await start(on);
  await clickLink();
  expect(external()).toEqual([URL]);
  expect(tabs).toEqual([]);
});

it('tells the agent of the thread the link is in of an address the host refuses, and shows nothing', async () => {
  const refusal = 'Refused to open a link in the default browser: unsupported scheme';
  refuse = refusal;
  await start(on);
  await clickLink();
  await vi.waitFor(() =>
    expect(appAction).toHaveBeenCalledWith({
      action: 'report_error',
      id: 'writer',
      error: expect.stringContaining(refusal),
    }),
  );
  // Not the thread the window happens to have selected.
  expect(appAction).not.toHaveBeenCalledWith(
    expect.objectContaining({ action: 'report_error', id: 'home' }),
  );
  expect(tabs).toEqual([]);
  expect(container.querySelector('[role="alert"], .toast, .error-banner')).toBeNull();
});

/** A link's menu, under a host whose settings are `config`, and its item `label` chosen. */
async function choose(config: Config, target: LinkMenuTarget, label: string) {
  await act(async () =>
    root.render(
      <KeyConfig value={config}>
        <LinkContextMenu x={0} y={0} target={target} onClose={() => {}} />
      </KeyConfig>,
    ),
  );
  const item = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(
    (each) => each.textContent === label,
  );
  expect(item, label).toBeDefined();
  await act(async () => item!.click());
}

const fileTarget: LinkMenuTarget = {
  kind: 'file',
  rawPath: 'src/main.rs',
  cwd: '/repo',
  host: null,
  href: 'src/main.rs',
  threadId: 'home',
  openSidePanel: () => {},
  capabilities: [],
  legacyGithubUrl: FORGE,
};
const webTarget: LinkMenuTarget = { kind: 'web', url: URL, threadId: 'home', isHttp: true };

it('opens Open on GitHub where Settings says, as a clicked link', async () => {
  await choose(defaultConfig, fileTarget, 'Open on GitHub');
  expect(tabs).toEqual([FORGE]);
  expect(external()).toEqual([]);

  await choose(on, fileTarget, 'Open on GitHub');
  expect(tabs).toEqual([FORGE]);
  expect(external()).toEqual([FORGE]);
});

it('keeps a link menu’s own choice of a River Pilot tab with the setting on', async () => {
  await choose(on, webTarget, 'Open in River Pilot tab');
  expect(tabs).toEqual([URL]);
  expect(external()).toEqual([]);
});

const updates = { status: null, open: false } as unknown as Updates;

async function renderSettings(config: Config) {
  await act(async () =>
    root.render(
      <Settings
        config={config}
        configPath="/fixture/config.toml"
        updates={updates}
        chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
        section={{ page: 'appearance' }}
        close={() => {}}
        fail={() => {}}
      />,
    ),
  );
}

const toggle = () =>
  [...container.querySelectorAll('label')]
    .find((label) => label.textContent === 'Open web links in the default browser')
    ?.querySelector('input');

it('saves the choice to the host from Appearance, off by default, and shows it on the next frame', async () => {
  vi.mocked(backend).mockResolvedValue({ models: [], errors: [], sounds: [] });
  // The host has not answered yet: the switch shows the click meanwhile.
  vi.mocked(appAction).mockImplementation(() => new Promise(() => {}));
  await renderSettings(defaultConfig);
  expect(toggle()!.checked).toBe(false);
  await act(async () => toggle()!.click());
  expect(appAction).toHaveBeenCalledExactlyOnceWith({
    action: 'set_config',
    patch: { webLinks: { defaultBrowser: true } },
  });
  expect(toggle()!.checked).toBe(true);

  // Reopened against a host that saved it.
  await act(async () => root.unmount());
  root = createRoot(container);
  await renderSettings(on);
  expect(toggle()!.checked).toBe(true);
});

it('does not offer the choice where there are no browser tabs, or the host cannot keep it', async () => {
  vi.mocked(backend).mockResolvedValue({ models: [], errors: [], sounds: [] });
  await renderSettings({ ...defaultConfig, webLinks: undefined });
  expect(toggle()).toBeUndefined();

  delete document.documentElement.dataset.mac;
  await renderSettings(defaultConfig);
  expect(toggle()).toBeUndefined();
});
