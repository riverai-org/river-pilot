// @vitest-environment jsdom
// The setup prompt in the window: when it shows, what holds it through a
// sign-in begun in it, and what lets it go.
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { act as appAction, backend } from '../src/api';
import { defaultConfig, type Config, type ProviderPreset } from '../src/types';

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
    return () => set.delete(callback);
  }),
  emit: vi.fn(async () => {}),
}));
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({}) }));
vi.mock('@tauri-apps/api/webview', () => ({
  getCurrentWebview: () => ({ setZoom: vi.fn(async () => {}) }),
}));
vi.mock('../src/windowWatch', () => ({ watchWindowFit: () => () => {} }));
vi.mock('../src/fullScreenPreference', () => ({ applyFullScreenPreference: async () => {} }));
vi.mock('../src/FullScreenSetting', () => ({ FullScreenSetting: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(),
  saveThread: vi.fn(async () => ({})),
  workflow: vi.fn(async () => ({ prs: [] })),
  backend: vi.fn(),
}));
vi.mock('../src/ThreadHeader', () => ({
  ThreadHeader: () => null,
  useDetails: () => ({ details: undefined, error: '' }),
  prefetchDetails: async () => {},
}));
vi.mock('../src/RecordPane', () => ({ RecordPane: () => null }));
vi.mock('../src/Activity', () => ({ Activity: () => null }));
// Settings page contents are immaterial to the App's mount/unmount lifecycle;
// render its real provider page rather than mocking every general-page host API.
vi.mock('../src/Settings', async (original) => {
  const actual = await original<typeof import('../src/Settings')>();
  return {
    Settings: (props: Parameters<typeof actual.Settings>[0]) => (
      <actual.Settings {...props} section="endpoints" />
    ),
  };
});
vi.mock('../src/StatusBar', () => ({ StatusBar: () => null }));
vi.mock('../src/Toast', () => ({ Toast: () => null, showToast: vi.fn() }));
vi.mock('../src/AppliedThemeMode', () => ({ AppliedThemeMode: () => null }));
vi.mock('../src/UpdateControls', () => ({
  useUpdates: () => ({ status: null, open: false }),
  UpdateDialog: () => null,
}));

const preset: ProviderPreset = {
  id: 'chatgpt',
  name: 'ChatGPT',
  description: '',
  connect: 'sign-in',
  signIn: 'chatgpt',
  default: true,
  order: 10,
  providers: [
    {
      id: 'chatgpt',
      name: 'ChatGPT',
      api: 'responses',
      baseUrl: 'https://chatgpt.com/backend-api/codex',
      auth: 'bearer',
      credential: 'session:chatgpt',
      models: { fixed: ['gpt-5.5'] },
    },
  ],
};
let container: HTMLDivElement;
let root: Root;
let hostConfig: Config;
let completePatch: () => void;
let status = {
  signedIn: false,
  ready: false,
  requiresReauth: false,
  email: null,
  plan: null,
  pending: false,
  error: null,
};
const emit = (name: string, payload: unknown) =>
  native.listeners.get(name)?.forEach((fn) => fn({ payload }));
const prompt = () => container.querySelector('[aria-label="Set up a model provider"]');
const button = (label: string) =>
  [...container.querySelectorAll<HTMLButtonElement>('button')].find(
    (button) => button.textContent === label,
  )!;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  sessionStorage.clear();
  const storage = new Map<string, string>();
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
  hostConfig = {
    ...defaultConfig,
    defaultWorkspace: '/tmp/project',
    providers: [],
    defaultModel: 'gpt-5.5',
  };
  status = {
    signedIn: false,
    ready: false,
    requiresReauth: false,
    email: null,
    plan: null,
    pending: false,
    error: null,
  };
  vi.mocked(backend).mockImplementation(async (method: string) => {
    if (method === 'attach')
      return { state: 'connected', daemon: { capabilities: ['model_availability'] } };
    if (method === 'provider_presets') return [preset];
    if (method === 'model_availability') {
      // bb37692 correctly identifies a configured signed-out account as waiting.
      if (hostConfig.providers.some((provider) => provider.credential === 'none') || status.ready)
        return { available: true };
      return {
        available: false,
        default: null,
        waiting: hostConfig.providers.length ? ['ChatGPT'] : [],
      };
    }
    if (method === 'models') return { models: [], errors: [] };
    if (method === 'sounds') return { sounds: [] };
    return { docs: [], skills: [], invalidSkills: [] };
  });
  native.invoke.mockImplementation(async (command, args) => {
    if (command === 'rows') return { entries: [], through: 1 };
    if (command === 'views') return { outstandingRequests: [], closable: [] };
    if (command === 'snapshot')
      return {
        warps: [],
        welcome: { threadId: null, dismissed: true },
        config: hostConfig,
        configPath: '/tmp/config.toml',
        home: '/tmp',
        project: null,
        launchThreads: null,
        error: null,
      };
    if (command === 'transcript_page') return { threadId: args?.threadId, items: [], before: null };
    if (command === 'vendor_sign_ins') return ['openai'];
    if (command === 'installed_font_families') return [];
    if (command === 'chatgpt_status') return { ...status };
    if (command === 'chatgpt_begin') {
      status.pending = true;
      return null;
    }
    if (command === 'chatgpt_cancel') {
      status.pending = false;
      return null;
    }
    if (command === 'attach_host') return '';
    return undefined;
  });
  vi.mocked(appAction).mockImplementation(async (action) => {
    if (action.action !== 'set_config') return {} as never;
    hostConfig = { ...hostConfig, ...(action.patch as Partial<Config>) };
    emit('river-pilot-config', hostConfig);
    await new Promise<void>((resolve) => {
      completePatch = resolve;
    });
    return {} as never;
  });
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

it('keeps the card and starts ChatGPT sign-in when its config event precedes the action response', async () => {
  await act(async () => root.render(<App />));
  expect(prompt()).not.toBeNull();
  expect(button('Continue with ChatGPT')).toBeDefined();
  await act(async () => button('Continue with ChatGPT').click());
  expect(hostConfig.providers).toHaveLength(1);
  const kept = !!prompt();
  await act(async () => completePatch());
  const begun = native.invoke.mock.calls.filter(([command]) => command === 'chatgpt_begin').length;
  expect({ kept, begun }).toEqual({ kept: true, begun: 1 });
});

it('shows launch setup for a single saved signed-out provider', async () => {
  hostConfig.providers = preset.providers;
  await act(async () => root.render(<App />));
  expect(prompt()).not.toBeNull();
});

it('moves the setup card out of the way of the provider settings it opens', async () => {
  await act(async () => root.render(<App />));
  expect(prompt()).not.toBeNull();
  await act(async () => button('Use other providers').click());
  expect(container.querySelector('[aria-label="Settings"]')).not.toBeNull();
  expect(prompt()).toBeNull();
});

it('ends the sign-in hold when Cancel returns to choices and own-provider setup succeeds', async () => {
  await act(async () => root.render(<App />));
  await act(async () => button('Continue with ChatGPT').click());
  await act(async () => completePatch());
  expect(status.pending).toBe(true);
  await act(async () => button('Cancel').click());
  expect(status.pending).toBe(false);
  await act(async () => button('Use other providers').click());
  expect(container.querySelector('[aria-label="Settings"]')).not.toBeNull();
  await act(async () => {
    hostConfig = {
      ...hostConfig,
      providers: [
        {
          id: 'local',
          name: 'Local',
          api: 'responses',
          baseUrl: 'http://localhost:8000',
          credential: 'none',
        },
      ],
    };
    emit('river-pilot-config', hostConfig);
  });
  await act(async () =>
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })),
  );
  expect(container.querySelector('[aria-label="Settings"]')).toBeNull();
  expect(prompt()).toBeNull();
});

it('does not forget a pending sign-in when Settings temporarily hides the card', async () => {
  await act(async () => root.render(<App />));
  await act(async () => button('Continue with ChatGPT').click());
  await act(async () => completePatch());
  expect(status.pending).toBe(true);
  await act(async () => emit('river-pilot-open-settings', null));
  expect(prompt()).toBeNull();
  await act(async () => {
    status = { ...status, pending: false, signedIn: true, ready: true };
    emit('river-pilot-chatgpt', null);
  });
  await act(async () =>
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })),
  );
  expect(container.querySelector('[aria-label="Settings"]')).toBeNull();
  expect(prompt()).toBeNull();
});
