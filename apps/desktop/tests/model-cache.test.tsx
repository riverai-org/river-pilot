// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { Palette } from '../src/Palette';
import { useLoadedModels, useModelCatalog } from '../src/model-catalog';
import { defaultConfig, type Config, type ModelList } from '../src/types';

vi.mock('../src/api', () => ({ backend: vi.fn() }));
const list: ModelList = {
  models: [
    { id: 'gpt-5.5', owner: 'openai', api: 'responses' },
    { id: 'claude-opus-5', owner: 'anthropic', api: 'messages' },
  ],
  errors: [],
};
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
let config: Config;
let sequence = 0;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  Element.prototype.scrollIntoView = vi.fn();
  config = {
    ...defaultConfig,
    providers: [{ ...defaultConfig.providers[0], baseUrl: `https://provider-${sequence++}.test` }],
  };
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  vi.mocked(backend).mockResolvedValue(list);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((accept, fail) => {
    resolve = accept;
    reject = fail;
  });
  return { promise, resolve, reject };
}

function CatalogConsumer() {
  const catalog = useModelCatalog(config);
  return <output>{catalog.list?.models.length ?? 0}</output>;
}

async function open() {
  await act(async () => {
    root.render(
      <Palette
        config={config}
        current="gpt-5.5"
        currentEffort="high"
        currentWindow={0}
        recent={[]}
        choose={vi.fn()}
        close={vi.fn()}
      />,
    );
  });
}

async function close() {
  await act(async () => root.render(null));
}

it('reopens with cached choices without waiting for or requesting the backend', async () => {
  await open();
  vi.mocked(backend).mockImplementation(() => new Promise(() => {}));
  const samples = [];
  for (let index = 0; index < 3; index++) {
    await close();
    await open();
    samples.push({
      requests: vi.mocked(backend).mock.calls.length,
      choices: container.querySelectorAll('[role="option"]').length,
    });
  }
  expect(samples).toEqual(Array.from({ length: 3 }, () => ({ requests: 1, choices: 2 })));
});

it('shows cold loading and shares the pending request across reopenings and consumers', async () => {
  const pending = deferred<ModelList>();
  vi.mocked(backend).mockReturnValue(pending.promise);
  await open();
  expect(container.querySelector('[role="status"]')?.textContent).toContain('Loading models');
  await close();
  await open();
  expect(backend).toHaveBeenCalledTimes(1);
  await act(async () => pending.resolve(list));
  expect(container.querySelectorAll('[role="option"]')).toHaveLength(2);
  await act(async () => root.render(<CatalogConsumer />));
  expect(container.querySelector('output')?.textContent).toBe('2');
  expect(backend).toHaveBeenCalledTimes(1);
});

it('keeps cached choices interactive during a stale refresh and publishes the new list', async () => {
  vi.useFakeTimers();
  await open();
  await close();
  vi.advanceTimersByTime(5 * 60_000);
  const pending = deferred<ModelList>();
  vi.mocked(backend).mockReturnValue(pending.promise);
  await open();
  expect(backend).toHaveBeenCalledTimes(2);
  expect(container.querySelectorAll('[role="option"]')).toHaveLength(2);
  expect(container.querySelector('[role="status"]')?.textContent).toContain('Refreshing models');
  const option = container.querySelectorAll<HTMLElement>('[role="option"]')[1];
  await act(async () => option.click());
  expect(option.getAttribute('aria-selected')).toBe('true');
  expect(container.querySelector<HTMLInputElement>('input')?.disabled).toBe(false);
  await close();
  await open();
  expect(backend).toHaveBeenCalledTimes(2);
  await act(async () =>
    pending.resolve({
      models: [...list.models, { id: 'new-model', owner: 'openai', api: 'responses' }],
      errors: [],
    }),
  );
  expect(container.querySelectorAll('[role="option"]')).toHaveLength(3);
  expect(container.querySelector('[role="status"]')?.textContent).not.toContain('Refreshing');
});

it('keeps cached choices after a failed refresh and retries on the next opening', async () => {
  vi.useFakeTimers();
  await open();
  await close();
  vi.advanceTimersByTime(5 * 60_000);
  const pending = deferred<ModelList>();
  vi.mocked(backend).mockReturnValue(pending.promise);
  await open();
  await act(async () => pending.reject(new Error('Provider unavailable')));
  expect(container.querySelectorAll('[role="option"]')).toHaveLength(2);
  expect(container.querySelector('[role="alert"]')?.textContent).toContain('Provider unavailable');
  expect(container.querySelector('[role="status"]')?.textContent).not.toContain('Refreshing');
  vi.mocked(backend).mockResolvedValue(list);
  await close();
  await open();
  expect(backend).toHaveBeenCalledTimes(3);
  expect(container.querySelector('[role="alert"]')).toBeNull();
});

it('retains cached choices when every provider fails and backs off for thirty seconds', async () => {
  vi.useFakeTimers();
  await open();
  await close();
  vi.advanceTimersByTime(5 * 60_000);
  vi.mocked(backend).mockResolvedValue({
    models: [],
    errors: [{ endpoint: 'gateway', error: 'Provider unavailable' }],
  });
  await open();
  expect(container.querySelectorAll('[role="option"]')).toHaveLength(2);
  expect(container.querySelector('.palette-errors')?.textContent).toContain('Provider unavailable');
  await close();
  await open();
  expect(backend).toHaveBeenCalledTimes(2);
  await close();
  vi.advanceTimersByTime(30_000);
  vi.mocked(backend).mockResolvedValue(list);
  await open();
  expect(backend).toHaveBeenCalledTimes(3);
  expect(container.querySelector('.palette-errors')).toBeNull();
});

it('shares a partial list without querying failed providers on every opening', async () => {
  vi.mocked(backend).mockResolvedValue({
    ...list,
    errors: [{ endpoint: 'gemini', error: 'Provider unavailable' }],
  });
  await open();
  await close();
  await open();
  expect(backend).toHaveBeenCalledTimes(1);
  expect(container.querySelectorAll('[role="option"]')).toHaveLength(2);
});

it('invalidates provider changes, ignores unrelated settings, and isolates late responses', async () => {
  const pending = deferred<ModelList>();
  vi.mocked(backend).mockReturnValueOnce(pending.promise);
  await open();
  config = {
    ...config,
    providers: [{ ...config.providers[0], credential: 'env:CHANGED_KEY' }],
  };
  vi.mocked(backend).mockResolvedValue({ models: [list.models[0]], errors: [] });
  await open();
  expect(backend).toHaveBeenCalledTimes(2);
  await act(async () => pending.resolve(list));
  expect(container.querySelectorAll('[role="option"]')).toHaveLength(1);
  config = { ...config, defaultEffort: 'low' };
  await open();
  expect(backend).toHaveBeenCalledTimes(2);
});

it('shows a loaded list where it is only read, rendering nothing while a load starts or fails', async () => {
  const renders: (number | undefined)[] = [];
  function Reader() {
    const models = useLoadedModels(config);
    renders.push(models?.models.length);
    return null;
  }
  const failing = deferred<ModelList>();
  vi.mocked(backend).mockReturnValueOnce(failing.promise).mockResolvedValueOnce(list);
  await act(async () => root.render(<Reader />));
  // Reading never asks the host.
  expect(backend).not.toHaveBeenCalled();
  const other = createRoot(document.createElement('div'));
  await act(async () => other.render(<CatalogConsumer />));
  expect(backend).toHaveBeenCalledTimes(1);
  await act(async () => failing.reject(new Error('down')));
  expect(renders).toEqual([undefined]);
  await act(async () => other.render(<CatalogConsumer key="again" />));
  await act(async () => undefined);
  expect(renders).toEqual([undefined, 2]);
  await act(async () => other.unmount());
});
