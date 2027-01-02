// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { setHostsForTest } from '../src/hosts';
import { LinkError } from '../src/linkError';
import { StatusBar, type ModelRoute } from '../src/StatusBar';
import { defaultConfig, type Config, type Thread } from '../src/types';

const eventListeners = vi.hoisted(
  () => new Map<string, Set<(event: { payload: unknown }) => void>>(),
);
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (event: string, handler: (event: { payload: unknown }) => void) => {
    let set = eventListeners.get(event);
    if (!set) {
      set = new Set();
      eventListeners.set(event, set);
    }
    set.add(handler);
    return () => {
      set.delete(handler);
    };
  }),
}));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('../src/api', () => ({ backend: vi.fn(), workflow: vi.fn(), act: vi.fn() }));
// This computer's daemon asks a linked host its routes.
const modelChanges = vi.hoisted(() => vi.fn(() => 0));
vi.mock('../src/model-catalog', () => ({
  useAsksHost: () => true,
  useLoadedModels: () => undefined,
  useModelChanges: modelChanges,
}));

function emitEvent(event: string, payload: unknown = null) {
  for (const handler of eventListeners.get(event) ?? []) {
    handler({ payload });
  }
}

/** How the host answers `model_route`; every other call stays unanswered. */
let answerRoute: () => Promise<ModelRoute>;
let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  setHostsForTest({ self: { id: 'mac', name: 'studio-mini' }, hosts: [] });
  vi.mocked(backend).mockImplementation(((method: string) =>
    method === 'model_route' ? answerRoute() : new Promise(() => {})) as typeof backend);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  eventListeners.clear();
  vi.mocked(backend).mockReset();
  vi.unstubAllGlobals();
});

/** Shows the bar for a thread on `host`, this computer by default, whose model is `model`. */
async function renderBar(
  model: string,
  config: Config = defaultConfig,
  host = 'mac',
  attach: Parameters<typeof StatusBar>[0]['attach'] = { state: 'local' },
  chatgpt?: Parameters<typeof StatusBar>[0]['chatgpt'],
) {
  const thread = { id: 't', host, model, status: 'idle', placement: 'active' } as Thread;
  await act(async () =>
    root.render(
      <StatusBar
        chatgpt={chatgpt}
        attach={attach}
        refreshAll={() => {}}
        openHosts={() => {}}
        thread={thread}
        threads={[thread]}
        config={config}
        home=""
        fail={() => {}}
        openEndpoints={() => {}}
      />,
    ),
  );
}

const button = () =>
  container.querySelector<HTMLButtonElement>('button[aria-label="Model backend"]')!;
/** The backend's dot: its class, and the state it names for whoever cannot tell its colour. */
const dot = () => {
  const node = button().querySelector<HTMLElement>('.status-dot')!;
  return {
    className: node.className,
    role: node.getAttribute('role'),
    label: node.getAttribute('aria-label'),
    title: node.title,
  };
};

it('shows a route that failed to resolve red, and says so', async () => {
  answerRoute = () => Promise.reject(new Error('No provider lists "lost-model"'));
  await renderBar('lost-model');
  expect(backend).toHaveBeenCalledWith('model_route', { model: 'lost-model' });
  expect(dot()).toEqual({
    className: 'status-dot failed',
    role: 'img',
    label: 'Route unavailable',
    title: 'Route unavailable',
  });
  expect(button().textContent).toBe('Route unavailable');
  expect(button().title).toContain('No provider lists "lost-model"');
});

it('shows a route still resolving orange and pulsing, and says so', async () => {
  answerRoute = () => new Promise(() => {});
  await renderBar('pending-model');
  expect(backend).toHaveBeenCalledWith('model_route', { model: 'pending-model' });
  expect(dot()).toEqual({
    className: 'status-dot connecting',
    role: 'img',
    label: 'Resolving route…',
    title: 'Resolving route…',
  });
  expect(button().textContent).toBe('Resolving route…');
});

it('shows a route the host resolved green, and says so', async () => {
  answerRoute = async () => ({
    provider: 'chatgpt',
    providerName: 'ChatGPT',
    model: 'resolved-model',
    baseUrl: 'https://relay.example/codex',
    api: 'Responses',
    auth: 'session:chatgpt',
  });
  await renderBar('resolved-model');
  expect(backend).toHaveBeenCalledWith('model_route', { model: 'resolved-model' });
  expect(dot()).toEqual({
    className: 'status-dot connected',
    role: 'img',
    label: 'Route resolved',
    title: 'Route resolved',
  });
  expect(button().textContent).toBe('ChatGPT');
  expect(button().title).toContain('Responses API → relay.example');
});

it('shows the local ChatGPT plan only for its own ready route, never a linked host', async () => {
  const account = {
    status: {
      signedIn: true,
      ready: true,
      requiresReauth: false,
      email: null,
      plan: 'plus',
      pending: false,
      error: null,
    },
    phase: null,
    error: '',
    act: vi.fn(),
  };
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [{ id: 'vm', name: 'vm-1', state: 'connected', rttMs: 41, synced: true }],
  });
  answerRoute = async () => ({
    provider: 'chatgpt',
    providerName: 'ChatGPT',
    model: 'fixture-account',
    baseUrl: 'https://relay.example/codex',
    api: 'Responses',
    auth: 'session:chatgpt',
    account: 'chatgpt',
  });
  const chip = () => container.querySelector('.usage-limits-chip');
  await renderBar('fixture-account', defaultConfig, 'mac', undefined, account);
  expect(button().textContent).toBe('ChatGPT');
  expect(chip()?.textContent).toContain('Plus');
  expect(chip()?.textContent).not.toContain('ChatGPT');
  // A sign-in can change which account serves the same unqualified model.
  const original = answerRoute;
  let resolve!: (route: ModelRoute) => void;
  answerRoute = () =>
    new Promise((done) => {
      resolve = done;
    });
  modelChanges.mockReturnValue(1);
  await renderBar('fixture-account', defaultConfig, 'mac', undefined, account);
  expect(chip()).toBeNull();
  await act(async () => resolve({ ...HOSTED_ROUTE, model: 'fixture-account', account: 'hosted' }));
  expect(chip()).toBeNull();
  expect(button().textContent).toBe('Hosted');
  answerRoute = original;
  modelChanges.mockReturnValue(0);
  await renderBar('fixture-account', defaultConfig, 'vm', undefined, account);
  expect(chip()).toBeNull();
  await renderBar('fixture-account', defaultConfig, 'mac', undefined, {
    ...account,
    phase: 'sign_out',
  });
  expect(chip()).toBeNull();
  await renderBar('fixture-account', defaultConfig, 'mac', undefined, { ...account, status: null });
  expect(chip()).toBeNull();
});

it('names a linked host’s grouped provider by its group, as that host names it', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [{ id: 'vm', name: 'vm-1', state: 'connected', rttMs: 41, synced: true }],
  });
  answerRoute = async () => ({
    provider: 'hosted-messages',
    providerName: 'Hosted · Messages',
    groupName: 'Hosted',
    model: 'claude-fixture',
    baseUrl: 'https://hosted.example/v1',
    api: 'Messages',
    auth: 'session:hosted',
  });
  await renderBar('claude-fixture', defaultConfig, 'vm');
  expect(backend).toHaveBeenCalledWith('model_route', { model: 'claude-fixture', host: 'vm' });
  expect(button().textContent).toBe('Hosted');
  expect(button().title).toMatch(/^Hosted · Messages API → hosted\.example · session:hosted\./);
});

it('shows a known provider green at once, without asking the host', async () => {
  await renderBar('google/gemini-4-argon');
  expect(backend).not.toHaveBeenCalledWith('model_route', expect.anything());
  expect(dot()).toEqual({
    className: 'status-dot connected',
    role: 'img',
    label: 'Route resolved',
    title: 'Route resolved',
  });
  expect(button().textContent).toBe('Google');
  expect(button().title).toContain('API → generativelanguage.googleapis.com');
});

it('shows a backend that is not set up grey, and says so', async () => {
  await renderBar('', { ...defaultConfig, defaultModel: '', providers: [] });
  expect(backend).not.toHaveBeenCalledWith('model_route', expect.anything());
  expect(dot()).toEqual({
    className: 'status-dot idle',
    role: 'img',
    label: 'Not set up',
    title: 'Not set up',
  });
  expect(button().title).toBe('Click to set up providers.');
});

const HOSTED_ROUTE: ModelRoute = {
  provider: 'hosted-messages',
  providerName: 'Hosted · Messages',
  groupName: 'Hosted',
  model: 'reconnect-fixture',
  baseUrl: 'https://hosted.example/v1',
  api: 'Messages',
  auth: 'session:hosted',
};

it('waits until a reconnecting linked host has control and data up before calling model_route', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [
      {
        id: 'vm',
        name: 'vm-1',
        state: 'connected',
        data: 'up',
        synced: true,
        daemon: { capabilities: ['hosts', 'refresh_models'] },
      },
    ],
  });
  answerRoute = async () => HOSTED_ROUTE;
  await renderBar('reconnect-fixture-gap', defaultConfig, 'vm');
  expect(button().textContent).toBe('Hosted');
  expect(dot().className).toBe('status-dot connected');

  // Drop into reconnecting, then control-up while data is still down:
  // neither transition fires model_route or latches Route unavailable.
  vi.mocked(backend).mockClear();
  answerRoute = () => Promise.reject(new Error('must not be called while link is not ready'));
  await act(async () =>
    setHostsForTest({
      self: { id: 'mac', name: 'studio-mini' },
      hosts: [{ id: 'vm', name: 'vm-1', state: 'reconnecting', since: new Date().toISOString() }],
    }),
  );
  expect(backend).not.toHaveBeenCalledWith('model_route', expect.anything());
  expect(button().textContent).toBe('Hosted');
  expect(dot().className).toBe('status-dot connected');

  await act(async () =>
    setHostsForTest({
      self: { id: 'mac', name: 'studio-mini' },
      hosts: [
        {
          id: 'vm',
          name: 'vm-1',
          state: 'connected',
          data: 'down',
          synced: false,
          daemon: { capabilities: ['hosts', 'refresh_models'] },
        },
      ],
    }),
  );
  expect(backend).not.toHaveBeenCalledWith('model_route', expect.anything());
  expect(dot().className).toBe('status-dot connected');

  // Once data comes up, model_route fires cleanly and resolves.
  answerRoute = async () => HOSTED_ROUTE;
  await act(async () =>
    setHostsForTest({
      self: { id: 'mac', name: 'studio-mini' },
      hosts: [
        {
          id: 'vm',
          name: 'vm-1',
          state: 'connected',
          data: 'up',
          synced: true,
          daemon: { capabilities: ['hosts', 'refresh_models'] },
        },
      ],
    }),
  );
  expect(backend).toHaveBeenCalledWith('model_route', {
    model: 'reconnect-fixture-gap',
    host: 'vm',
  });
  expect(button().textContent).toBe('Hosted');
  expect(dot().className).toBe('status-dot connected');
});

it('clears Route unavailable and recovers when a linked host upgrades or reconnects', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [
      {
        id: 'vm',
        name: 'vm-1',
        state: 'connected',
        data: 'up',
        synced: true,
        daemon: { capabilities: ['hosts'] },
      },
    ],
  });
  const oldDaemonError = 'vm-1 runs a River Pilot daemon from before model_route; update it';
  answerRoute = () => Promise.reject(new Error(oldDaemonError));
  await renderBar('upgrade-fixture', defaultConfig, 'vm');
  expect(dot().className).toBe('status-dot failed');
  expect(button().textContent).toBe('Route unavailable');
  expect(button().title).toContain(oldDaemonError);

  // Disconnecting clears the stale red error instead of leaving it latched.
  vi.mocked(backend).mockClear();
  await act(async () =>
    setHostsForTest({
      self: { id: 'mac', name: 'studio-mini' },
      hosts: [{ id: 'vm', name: 'vm-1', state: 'reconnecting', since: new Date().toISOString() }],
    }),
  );
  expect(backend).not.toHaveBeenCalledWith('model_route', expect.anything());
  expect(dot().className).toBe('status-dot connecting');
  expect(button().textContent).toBe('Resolving route…');

  // Reconnecting with the upgraded daemon resolves the route cleanly.
  answerRoute = async () => HOSTED_ROUTE;
  await act(async () =>
    setHostsForTest({
      self: { id: 'mac', name: 'studio-mini' },
      hosts: [
        {
          id: 'vm',
          name: 'vm-1',
          state: 'connected',
          data: 'up',
          synced: true,
          daemon: { capabilities: ['hosts', 'refresh_models'] },
        },
      ],
    }),
  );
  expect(backend).toHaveBeenCalledWith('model_route', { model: 'upgrade-fixture', host: 'vm' });
  expect(dot().className).toBe('status-dot connected');
  expect(button().textContent).toBe('Hosted');
});

it('recovers from Route unavailable across a fast restart batched into one render', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [
      {
        id: 'vm',
        name: 'vm-1',
        state: 'connected',
        data: 'up',
        synced: true,
        daemon: { capabilities: ['hosts', 'refresh_models'] },
      },
    ],
  });
  answerRoute = () => Promise.reject(new Error('No provider lists "fast-restart-fixture"'));
  await renderBar('fast-restart-fixture', defaultConfig, 'vm');
  expect(dot().className).toBe('status-dot failed');
  expect(button().textContent).toBe('Route unavailable');

  // A fast drop + reconnect arriving before React renders `up === false` still
  // bumps the host's connection epoch and triggers a clean re-resolve.
  vi.mocked(backend).mockClear();
  answerRoute = async () => HOSTED_ROUTE;
  await act(async () => {
    setHostsForTest({
      self: { id: 'mac', name: 'studio-mini' },
      hosts: [{ id: 'vm', name: 'vm-1', state: 'reconnecting', since: new Date().toISOString() }],
    });
    setHostsForTest({
      self: { id: 'mac', name: 'studio-mini' },
      hosts: [
        {
          id: 'vm',
          name: 'vm-1',
          state: 'connected',
          data: 'up',
          synced: true,
          daemon: { capabilities: ['hosts', 'refresh_models'] },
        },
      ],
    });
  });
  expect(backend).toHaveBeenCalledWith('model_route', {
    model: 'fast-restart-fixture',
    host: 'vm',
  });
  expect(dot().className).toBe('status-dot connected');
  expect(button().textContent).toBe('Hosted');
});

it('recovers from Route unavailable on peer-synced even without an observed state drop', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [
      {
        id: 'vm',
        name: 'vm-1',
        state: 'connected',
        data: 'up',
        synced: true,
        daemon: { capabilities: ['hosts', 'refresh_models'] },
      },
    ],
  });
  answerRoute = () => Promise.reject(new Error('No provider lists "peer-sync-fixture"'));
  await renderBar('peer-sync-fixture', defaultConfig, 'vm');
  expect(dot().className).toBe('status-dot failed');
  expect(button().textContent).toBe('Route unavailable');

  // Another host's sync does not disturb this host's state.
  vi.mocked(backend).mockClear();
  await act(async () => emitEvent('river-pilot-peer-synced', { host: 'other-vm' }));
  expect(backend).not.toHaveBeenCalledWith('model_route', expect.anything());
  expect(dot().className).toBe('status-dot failed');

  // First retry after sync hits a transient link error: must clear red instead of latching.
  answerRoute = () => Promise.reject(new LinkError('Not connected to vm-1'));
  await act(async () => emitEvent('river-pilot-peer-synced', { host: 'vm' }));
  expect(backend).toHaveBeenCalledWith('model_route', { model: 'peer-sync-fixture', host: 'vm' });
  expect(dot().className).toBe('status-dot connecting');
  expect(button().textContent).toBe('Resolving route…');

  // Next sync succeeds cleanly.
  answerRoute = async () => HOSTED_ROUTE;
  await act(async () => emitEvent('river-pilot-peer-synced', { host: 'vm' }));
  expect(dot().className).toBe('status-dot connected');
  expect(button().textContent).toBe('Hosted');
});

it('re-resolves and clears Route unavailable when a connected host gains capabilities', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [
      {
        id: 'vm',
        name: 'vm-1',
        state: 'connected',
        data: 'up',
        synced: true,
        daemon: { capabilities: ['hosts'] },
      },
    ],
  });
  answerRoute = () =>
    Promise.reject(new Error('vm-1 runs a River Pilot daemon from before model_route; update it'));
  await renderBar('cap-change-fixture', defaultConfig, 'vm');
  expect(dot().className).toBe('status-dot failed');

  vi.mocked(backend).mockClear();
  answerRoute = async () => HOSTED_ROUTE;
  await act(async () =>
    setHostsForTest({
      self: { id: 'mac', name: 'studio-mini' },
      hosts: [
        {
          id: 'vm',
          name: 'vm-1',
          state: 'connected',
          data: 'up',
          synced: true,
          daemon: { capabilities: ['hosts', 'refresh_models'] },
        },
      ],
    }),
  );
  expect(backend).toHaveBeenCalledWith('model_route', { model: 'cap-change-fixture', host: 'vm' });
  expect(dot().className).toBe('status-dot connected');
  expect(button().textContent).toBe('Hosted');
});

it('gates linked-host model_route on the window attach link as well as the peer link', async () => {
  setHostsForTest({
    self: { id: 'mac', name: 'studio-mini' },
    hosts: [
      {
        id: 'vm',
        name: 'vm-1',
        state: 'connected',
        data: 'up',
        synced: true,
        daemon: { capabilities: ['hosts', 'refresh_models'] },
      },
    ],
  });
  answerRoute = () => Promise.reject(new Error('No provider lists "attach-drop-fixture"'));
  await renderBar('attach-drop-fixture', defaultConfig, 'vm', {
    state: 'connected',
    host: 'hub',
    data: 'up',
  });
  expect(dot().className).toBe('status-dot failed');
  expect(button().textContent).toBe('Route unavailable');

  // If the window's own attach link drops while the peer link snapshot still says connected,
  // clear the stale error and do not fire model_route until attach returns with data up.
  vi.mocked(backend).mockClear();
  await renderBar('attach-drop-fixture', defaultConfig, 'vm', {
    state: 'reconnecting',
    host: 'hub',
    since: new Date().toISOString(),
    attempts: 1,
    error: 'disconnected',
  });
  expect(backend).not.toHaveBeenCalledWith('model_route', expect.anything());
  expect(dot().className).toBe('status-dot connecting');

  await renderBar('attach-drop-fixture', defaultConfig, 'vm', {
    state: 'connected',
    host: 'hub',
    data: 'down',
  });
  expect(backend).not.toHaveBeenCalledWith('model_route', expect.anything());

  answerRoute = async () => HOSTED_ROUTE;
  await renderBar('attach-drop-fixture', defaultConfig, 'vm', {
    state: 'connected',
    host: 'hub',
    data: 'up',
  });
  expect(backend).toHaveBeenCalledWith('model_route', { model: 'attach-drop-fixture', host: 'vm' });
  expect(dot().className).toBe('status-dot connected');
  expect(button().textContent).toBe('Hosted');
});
