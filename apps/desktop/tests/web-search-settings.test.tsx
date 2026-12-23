// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { WebSearchSettings, type WebSearchStatus } from '../src/WebSearchSettings';

vi.mock('../src/api', () => ({ backend: vi.fn() }));

const KEY = 'test-serper-key-0000';
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
let status: WebSearchStatus;

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

async function render() {
  await act(async () => {
    root.render(<WebSearchSettings />);
  });
}

const statusText = () => container.querySelector('[role="status"]')!.textContent;
const field = () => container.querySelector<HTMLInputElement>('input[type="password"]');
const button = (text: string) =>
  [...container.querySelectorAll('button')].find((button) => button.textContent === text);

async function type(value: string) {
  const input = field()!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function click(text: string) {
  await act(async () => button(text)!.click());
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  status = { configured: false, today: 3, dailyLimit: 10_000, threadDailyLimit: 50 };
  vi.mocked(backend).mockImplementation(async (method) => {
    if (method === 'web_search') return status;
    if (method === 'web_search_set_key') return (status = { ...status, configured: true });
    if (method === 'web_search_remove_key') return (status = { ...status, configured: false });
    throw new Error(`unexpected ${method}`);
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

it('saves a key from a masked field and never shows it again', async () => {
  await render();
  expect(statusText()).toBe('No API key saved');
  expect(container.textContent).toContain(`3 of ${new Intl.NumberFormat().format(10_000)}`);
  expect(field()!.autocomplete).toBe('off');
  expect(button('Save key')!.disabled).toBe(true);

  const save = deferred<WebSearchStatus>();
  vi.mocked(backend).mockImplementationOnce(() => save.promise);
  await type(KEY);
  await click('Save key');
  expect(backend).toHaveBeenCalledWith('web_search_set_key', { key: KEY });
  expect(statusText()).toBe('Saving key…');
  expect(button('Save key')!.disabled).toBe(true);
  await act(async () => save.resolve((status = { ...status, configured: true })));

  expect(statusText()).toBe('API key saved');
  expect(field()).toBeNull();
  expect(container.querySelector('[aria-label="Saved API key"]')).not.toBeNull();
  expect(container.innerHTML).not.toContain(KEY);
});

it('replaces and removes a saved key', async () => {
  status.configured = true;
  await render();
  expect(statusText()).toBe('API key saved');
  expect(field()).toBeNull();

  await click('Replace key');
  expect(field()!.value).toBe('');
  await type('another-key-0000');
  await click('Cancel');
  expect(field()).toBeNull();
  expect(backend).not.toHaveBeenCalledWith('web_search_set_key', expect.anything());

  await click('Replace key');
  await type('another-key-0000');
  await act(async () => {
    field()!.form!.requestSubmit();
  });
  expect(backend).toHaveBeenCalledWith('web_search_set_key', { key: 'another-key-0000' });
  expect(statusText()).toBe('API key saved');

  await click('Remove key');
  expect(backend).toHaveBeenCalledWith('web_search_remove_key', {});
  expect(statusText()).toBe('No API key saved');
  expect(field()).not.toBeNull();
});

it('keeps the typed key and shows the error inline when saving fails', async () => {
  await render();
  vi.mocked(backend).mockRejectedValueOnce(new Error('An API key has no spaces'));
  await type('bad key');
  await click('Save key');
  expect(container.querySelector('[role="alert"]')!.textContent).toContain(
    'An API key has no spaces',
  );
  expect(field()!.value).toBe('bad key');
  expect(statusText()).toBe('No API key saved');
});

it('says an account searches, where its queries go and what is left, until a key is saved', async () => {
  const acme = { name: 'Acme', disclosure: 'Acme passes each search to Serper.' };
  status.accounts = [{ ...acme, usedToday: 12, dailyLimit: 2000 }];
  await render();
  const limit = new Intl.NumberFormat().format(2000);
  expect(container.textContent).toContain('Threads on Acme’s models search with your Acme account.');
  expect(container.textContent).toContain('Each search goes to Acme. Acme passes each search to Serper.');
  expect(container.textContent).toContain(`Searches today: 12 of ${limit}.`);

  await type(KEY);
  await click('Save key');
  expect(container.textContent).not.toContain('search with your Acme account');
});
