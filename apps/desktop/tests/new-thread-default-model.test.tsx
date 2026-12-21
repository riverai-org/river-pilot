// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { NewThread } from '../src/NewThread';
import { act as appAction, backend, workflow } from '../src/api';
import { setHostsForTest } from '../src/hosts';
import { rememberEfforts } from '../src/models';
import { defaultConfig, type Config, type Thread } from '../src/types';

const native = vi.hoisted(() => ({
  invoke: vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>(),
  listeners: new Map<string, Set<(event: { payload: unknown }) => void>>(),
}));

vi.mock('@tauri-apps/api/core', () => ({ invoke: native.invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, callback: (event: { payload: unknown }) => void) => {
    const set = native.listeners.get(name) ?? new Set();
    set.add(callback);
    native.listeners.set(name, set);
    return () => {
      set.delete(callback);
    };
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
  act: vi.fn(async () => ({})),
  saveThread: vi.fn(async () => ({})),
  workflow: vi.fn(),
  backend: vi.fn(),
}));
vi.mock('../src/ThreadHeader', () => ({
  ThreadHeader: () => null,
  useDetails: () => ({ details: undefined, error: '' }),
  prefetchDetails: async () => {},
}));
vi.mock('../src/RecordPane', () => ({ RecordPane: () => null }));
vi.mock('../src/Activity', () => ({ Activity: () => null }));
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

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  Element.prototype.scrollIntoView = vi.fn();
  vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  storage = new Map();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  const session = new Map<string, string>();
  vi.stubGlobal('sessionStorage', {
    getItem: (key: string) => session.get(key) ?? null,
    setItem: (key: string, value: string) => session.set(key, value),
    removeItem: (key: string) => session.delete(key),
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
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  native.listeners.clear();
  vi.resetAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('uses config.defaultModel and config.defaultEffort for new threads even when another thread has a newer userModelAt', async () => {
  const existing: Thread = {
    id: 'older-carbon',
    title: 'Carbon thread',
    cwd: '/tmp/project',
    model: 'gemini-4-carbon',
    effort: 'medium',
    window: 0,
    contextWindow: null,
    instructions: '',
    placement: 'active',
    hold: '',
    position: 0,
    lastUsedAt: '2026-12-10T22:00:00.000Z',
    userModelAt: '2026-12-10T22:00:00.000Z',
    draft: '',
    document: '',
    scroll: 0,
    status: 'idle',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
  };
  const config: Config = {
    ...defaultConfig,
    defaultWorkspace: '/tmp/project',
    defaultModel: 'gemini-4-neon',
    defaultEffort: 'xhigh',
    providers: [
      {
        id: 'hosted',
        name: 'Hosted',
        api: 'responses',
        baseUrl: 'https://default-model.invalid/v1',
        credential: 'none',
      },
    ],
  };
  storage.set('river-pilot-selected', existing.id);

  const createdInputs: Record<string, unknown>[] = [];
  vi.mocked(appAction).mockResolvedValue({});
  vi.mocked(workflow).mockImplementation(async (threadId, operation, input) => {
    if (operation === 'create') {
      const payload = (input ?? {}) as Record<string, unknown>;
      createdInputs.push(payload);
      return {
        ...existing,
        id: threadId,
        title: String(payload.title ?? 'New thread'),
        model: String(payload.model ?? config.defaultModel),
        effort: String(payload.effort ?? config.defaultEffort),
      };
    }
    return { prs: [] };
  });
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'models')
      return {
        models: [
          {
            id: 'gemini-4-neon',
            api: 'responses',
            owner: 'hosted',
            efforts: ['low', 'medium', 'high', 'xhigh'],
          },
          {
            id: 'gemini-4-carbon',
            api: 'responses',
            owner: 'hosted',
            efforts: ['low', 'medium', 'high'],
          },
        ],
        errors: [],
        defaultModel: 'gemini-4-neon',
        defaultEffort: 'xhigh',
      };
    if (method === 'model_availability') return { available: true };
    if (method === 'provider_presets') return [];
    if (method === 'attach')
      return {
        state: 'connected',
        host: 'devbox',
        daemon: { capabilities: ['model_availability', 'host_models'] },
      };
    if (method === 'hosts')
      return { self: { id: 'self', name: 'devbox' }, hosts: [], config: { hosts: [] } };
    return { docs: [], skills: [], invalidSkills: [] };
  });
  native.invoke.mockImplementation(async (command, args) => {
    if (command === 'rows')
      return {
        entries: [
          {
            tbl: 'threads',
            key: existing.id,
            thread: existing.id,
            seq: 1,
            row: { id: existing.id, body: existing },
          },
        ],
        through: 1,
      };
    if (command === 'views') return { outstandingRequests: [], closable: [] };
    if (command === 'snapshot')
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
    if (command === 'transcript_page') return { threadId: args?.threadId, items: [], before: null };
    if (
      command === 'installed_font_families' ||
      command === 'app_notices' ||
      command === 'vendor_sign_ins'
    )
      return [];
    if (command === 'attach_host') return '';
    if (command === 'local_history_state') return { record: { state: 'none' } };
    return undefined;
  });

  await act(async () => {
    root.render(<App />);
  });
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });

  // Trigger quick new thread via Cmd+N.
  await act(async () => {
    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'n',
        code: 'KeyN',
        metaKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
  });

  expect(createdInputs).toHaveLength(1);
  expect(createdInputs[0]).toMatchObject({
    model: 'gemini-4-neon',
    effort: 'xhigh',
  });
});

it('clamps NewThread effort against the dialog’s currently selected host catalog id', async () => {
  const localProject = { root: '/Users/ada/code/app', name: 'app' };
  const remoteProject = { root: '/home/ada/code/app', name: 'app' };
  const modelId = 'hosted/host-scoped-effort-test';
  vi.mocked(backend).mockImplementation(async (method) =>
    method === 'model_route'
      ? { provider: 'hosted', model: 'host-scoped-effort-test' }
      : { models: [{ id: modelId }], errors: [] },
  );

  setHostsForTest({
    self: { id: 'host-local', name: 'ada-mbp' },
    hosts: [{ id: 'host-remote', name: 'vm-ada', state: 'connected', rttMs: 1 }],
    config: {
      defaultHost: '',
      hosts: [{ name: 'vm-ada', workspace: remoteProject.root, command: [] }],
    },
  });
  // Local catalog only supports up to high; the linked VM catalog (keyed by host id) supports xhigh.
  rememberEfforts([{ id: modelId, api: 'responses', efforts: ['low', 'medium', 'high'] }]);
  rememberEfforts(
    [{ id: modelId, api: 'responses', efforts: ['low', 'medium', 'high', 'xhigh'] }],
    'host-remote',
  );

  const createdInputs: Record<string, unknown>[] = [];
  vi.mocked(workflow).mockImplementation(async (id, operation, input) => {
    const payload = (input ?? {}) as Record<string, unknown>;
    const host = String(payload.host ?? '');
    if (operation === 'projects') return host ? [remoteProject] : [localProject];
    if (operation === 'worktrees')
      return [{ path: host ? remoteProject.root : localProject.root, branch: 'main', main: true }];
    if (operation === 'import_candidates') return [];
    if (operation === 'worktree_defaults') return { branch: 'new', destination: '/new' };
    if (operation === 'create') {
      createdInputs.push(payload);
      return {
        id,
        title: String(payload.title ?? 'Test'),
        host: host ? 'host-remote' : 'host-local',
        cwd: String(payload.cwd ?? ''),
        model: String(payload.model ?? modelId),
        effort: String(payload.effort ?? ''),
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
    throw new Error(`Unexpected operation: ${operation}`);
  });

  const renderLocal = (loadingSettings: boolean) =>
    root.render(
      <NewThread
        loadingSettings={loadingSettings}
        config={{ ...defaultConfig, defaultModel: modelId, defaultEffort: 'xhigh' }}
        model={loadingSettings ? defaultConfig.defaultModel : modelId}
        effort="xhigh"
        threads={[]}
        warps={[]}
        defaultWorkspace={localProject.root}
        created={vi.fn()}
        close={vi.fn()}
      />,
    );
  await act(async () => renderLocal(true));
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });

  const selectExistingWorkspace = async (path: string) => {
    await vi.waitFor(() => {
      const select = container.querySelector<HTMLSelectElement>('select[aria-label="Workspace"]');
      expect(select).not.toBeNull();
      expect([...select!.options].some((option) => option.value === path)).toBe(true);
    });
    const select = container.querySelector<HTMLSelectElement>('select[aria-label="Workspace"]')!;
    await act(async () => {
      select.value = path;
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
  };

  // Start on local host: effort clamps xhigh -> high for local catalog.
  await selectExistingWorkspace(localProject.root);
  const titleInput = container.querySelector<HTMLInputElement>('input[aria-label="Thread name"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
      titleInput,
      'Local clamped thread',
    );
    titleInput.dispatchEvent(new Event('input', { bubbles: true }));
  });
  const form = container.querySelector<HTMLFormElement>('form.new-thread-form')!;
  // The dialog opens immediately, but cannot submit the placeholder model.
  await act(async () => {
    form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  });
  expect(createdInputs).toHaveLength(0);
  await act(async () => renderLocal(false));
  await act(async () => {
    form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  });
  expect(createdInputs).toHaveLength(1);
  expect(createdInputs[0]).toMatchObject({
    host: '',
    model: modelId,
    effort: 'high',
  });

  // Switch the dialog's host to the remote VM, then submit: effort must keep xhigh for host-remote.
  await act(async () => {
    root.render(
      <NewThread
        key="remote"
        config={{ ...defaultConfig, defaultModel: modelId, defaultEffort: 'xhigh' }}
        model={modelId}
        effort="xhigh"
        threads={[]}
        warps={[]}
        defaultWorkspace={localProject.root}
        created={vi.fn()}
        close={vi.fn()}
      />,
    );
  });
  await act(async () => {
    container
      .querySelectorAll<HTMLButtonElement>('[role="radio"]')
      .forEach((button) => button.textContent === 'vm-ada' && button.click());
  });
  await selectExistingWorkspace(remoteProject.root);
  const remoteTitleInput = container.querySelector<HTMLInputElement>(
    'input[aria-label="Thread name"]',
  )!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
      remoteTitleInput,
      'Remote xhigh thread',
    );
    remoteTitleInput.dispatchEvent(new Event('input', { bubbles: true }));
  });
  const remoteForm = container.querySelector<HTMLFormElement>('form.new-thread-form')!;
  await act(async () => {
    remoteForm.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  });

  expect(createdInputs).toHaveLength(2);
  expect(createdInputs[1]).toMatchObject({
    host: 'vm-ada',
    model: modelId,
    effort: 'xhigh',
  });
});
