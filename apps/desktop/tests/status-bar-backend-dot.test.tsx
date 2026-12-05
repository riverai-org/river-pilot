// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { setHostsForTest } from '../src/hosts';
import { StatusBar, type ModelRoute } from '../src/StatusBar';
import { defaultConfig, type Config, type Thread } from '../src/types';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn() }));
vi.mock('../src/api', () => ({ backend: vi.fn(), workflow: vi.fn(), act: vi.fn() }));
// This computer's daemon asks a linked host its routes.
vi.mock('../src/model-catalog', () => ({ useAsksHost: () => true }));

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
  vi.mocked(backend).mockReset();
  vi.unstubAllGlobals();
});

/** Shows the bar for a thread on `host`, this computer by default, whose model is `model`. */
async function renderBar(model: string, config: Config = defaultConfig, host = 'mac') {
  const thread = { id: 't', host, model, status: 'idle', placement: 'active' } as Thread;
  await act(async () =>
    root.render(
      <StatusBar
        attach={{ state: 'local' }}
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
  expect(button().textContent).toBe('ChatGPT · relay.example');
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
  expect(button().textContent).toBe('Hosted · hosted.example');
  expect(button().title).toMatch(/^Messages API → hosted\.example · session:hosted\./);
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
  expect(button().textContent).toBe('Google · generativelanguage.googleapis.com');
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
