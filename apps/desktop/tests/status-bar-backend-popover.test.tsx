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

/** How this computer's host answers `model_route`; every other call stays unanswered. */
let answerRoute: () => Promise<ModelRoute>;
let container: HTMLDivElement;
let root: Root;
const openEndpoints = vi.fn();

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
  answerRoute = () => new Promise(() => {});
  vi.mocked(backend).mockImplementation(((method: string) =>
    method === 'model_route' ? answerRoute() : new Promise(() => {})) as typeof backend);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  openEndpoints.mockReset();
  vi.mocked(backend).mockReset();
  vi.unstubAllGlobals();
});

async function renderBar(model: string, config: Config = defaultConfig) {
  const thread = { id: 't', host: 'mac', model, status: 'idle', placement: 'active' } as Thread;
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
        openEndpoints={openEndpoints}
      />,
    ),
  );
}

const button = () =>
  container.querySelector<HTMLButtonElement>('button[aria-label="Model backend"]')!;
const label = () => button().querySelector('.backend-label')!.textContent;
const popover = () => document.querySelector<HTMLElement>('.backend-menu');
const manage = () => popover()!.querySelector<HTMLButtonElement>('[role="menuitem"]')!;

const custom: Config = {
  ...defaultConfig,
  providers: [
    {
      id: 'mine',
      name: 'Mine',
      api: 'chat',
      baseUrl: 'https://models.example.net:8443/v1',
      credential: 'token:secret',
    },
  ],
};

for (const { what, model, config, name, host, url } of [
  {
    what: 'a standard preset',
    model: 'openai/gpt-5',
    config: defaultConfig,
    name: 'OpenAI',
    host: 'api.openai.com',
    url: 'https://api.openai.com/v1',
  },
  {
    what: 'a custom provider',
    model: 'mine/vendor/model-id',
    config: custom,
    name: 'Mine',
    host: 'models.example.net:8443',
    url: 'https://models.example.net:8443/v1',
  },
])
  it(`names ${what} alone, with its host in the tooltip and the popover`, async () => {
    await renderBar(model, config);
    expect(label()).toBe(name);
    expect(button().textContent).not.toContain(host);
    expect(button().title).toContain(`API → ${host}`);
    expect(button().getAttribute('aria-expanded')).toBe('false');

    await act(async () => button().click());
    expect(openEndpoints).not.toHaveBeenCalled();
    expect(button().getAttribute('aria-expanded')).toBe('true');
    expect(popover()!.getAttribute('role')).toBe('menu');
    expect(popover()!.querySelector('.backend-popover-head')!.textContent).toContain(name);
    expect(popover()!.querySelector('.backend-popover-url')!.textContent).toBe(url);
    expect(popover()!.textContent).not.toContain('secret');
    // The popover's one action has focus, as a menu's does.
    expect(document.activeElement).toBe(manage());

    await act(async () => manage().click());
    expect(openEndpoints).toHaveBeenCalledTimes(1);
    expect(popover()).toBeNull();
  });

it('closes the popover on Escape, an outside click, or a second click', async () => {
  await renderBar('openai/gpt-5');
  await act(async () => button().click());
  expect(popover()).not.toBeNull();
  await act(async () =>
    document.activeElement!.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }),
    ),
  );
  expect(popover()).toBeNull();
  // Focus returns to the widget that opened it.
  expect(document.activeElement).toBe(button());

  await act(async () => button().click());
  expect(popover()).not.toBeNull();
  await act(async () => {
    document.body.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
    document.body.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
    document.body.click();
  });
  expect(popover()).toBeNull();

  await act(async () => button().click());
  expect(popover()).not.toBeNull();
  await act(async () => button().click());
  expect(popover()).toBeNull();
  expect(openEndpoints).not.toHaveBeenCalled();
});

it('names a grouped gateway route by its group, its host in the popover alone', async () => {
  answerRoute = async () => ({
    provider: 'gateway-gemini',
    providerName: 'Gateway (Gemini)',
    groupName: 'Gateway',
    model: 'gemini-fixture',
    baseUrl: 'https://models.example.net/v1',
    api: 'Interactions',
    auth: 'session:gateway',
  });
  await renderBar('gemini-fixture');
  expect(label()).toBe('Gateway');
  expect(button().title).toContain('Gateway · Interactions API → models.example.net');
  await act(async () => button().click());
  expect(popover()!.textContent).toContain('https://models.example.net/v1');
  expect(popover()!.textContent).toContain('gemini-fixture');
  expect(popover()!.textContent).toContain('Route resolved');
});

it('says why a route failed in the popover, and still offers the providers', async () => {
  answerRoute = () => Promise.reject(new Error('No provider lists "lost-model"'));
  await renderBar('lost-model');
  expect(label()).toBe('Route unavailable');
  await act(async () => button().click());
  expect(popover()!.querySelector('.backend-popover-error')!.textContent).toBe(
    'Error: No provider lists "lost-model"',
  );
  await act(async () => manage().click());
  expect(openEndpoints).toHaveBeenCalledTimes(1);
});

it('leaves an empty credential out of the tooltip', async () => {
  const keyless: Config = {
    ...defaultConfig,
    providers: [
      {
        id: 'local',
        name: 'Local',
        api: 'chat',
        baseUrl: 'http://127.0.0.1:8080/v1',
        credential: '',
      },
    ],
  };
  await renderBar('local/model-id', keyless);
  expect(button().title).toBe('Local · Chat Completions API → 127.0.0.1:8080. Click for details.');
});

it('opens the providers at once when none is set up', async () => {
  answerRoute = () => Promise.reject(new Error('unused'));
  await renderBar('', { ...defaultConfig, defaultModel: '' });
  expect(label()).toBe('');
  expect(button().title).toBe('Click to set up providers.');
  expect(button().hasAttribute('aria-expanded')).toBe(false);
  await act(async () => button().click());
  expect(openEndpoints).toHaveBeenCalledTimes(1);
  expect(popover()).toBeNull();
});

it('drops an open popover when the route goes away, so the next click opens the providers', async () => {
  const unset = { ...defaultConfig, defaultModel: '' };
  await renderBar('openai/gpt-5', unset);
  await act(async () => button().click());
  expect(document.activeElement).toBe(manage());
  await renderBar('', unset);
  expect(popover()).toBeNull();
  expect(button().hasAttribute('aria-expanded')).toBe(false);
  // Focus that was in the popover returns to the widget.
  expect(document.activeElement).toBe(button());
  await act(async () => button().click());
  expect(openEndpoints).toHaveBeenCalledTimes(1);
  // A route that comes back does not reopen it by itself.
  await renderBar('openai/gpt-5', unset);
  expect(popover()).toBeNull();
  expect(button().getAttribute('aria-expanded')).toBe('false');
});
