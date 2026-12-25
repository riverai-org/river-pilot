// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { DaemonCapabilities } from '../src/hooks';
import { Palette } from '../src/Palette';
import { defaultConfig, type ModelList } from '../src/types';

vi.mock('../src/api', () => ({ backend: vi.fn() }));

const listed: ModelList = {
  models: [
    { id: 'gpt-5.5', owner: 'openai', api: 'responses' },
    { id: 'claude-opus-5', owner: 'anthropic', api: 'messages' },
  ],
  errors: [],
};
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
let style: HTMLStyleElement;

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}

async function open(capabilities: string[], config = defaultConfig) {
  await act(async () => {
    root.render(
      <DaemonCapabilities value={capabilities}>
        <Palette
          config={config}
          current="claude-opus-5"
          currentEffort="high"
          currentWindow={null}
          recent={[]}
          choose={vi.fn()}
          close={vi.fn()}
        />
      </DaemonCapabilities>,
    );
  });
}
/** A config whose catalog no other test has loaded. */
const configFor = (name: string) => ({
  ...defaultConfig,
  providers: [{ ...defaultConfig.providers[0], baseUrl: `https://${name}.invalid/v1` }],
});
const refresh = () =>
  container.querySelector<HTMLButtonElement>('button[aria-label="Refresh models"]')!;
const options = () =>
  [...container.querySelectorAll('[role="option"]')].map((option) => option.textContent ?? '');
const selected = () =>
  container.querySelector('[role="option"][aria-selected="true"]')?.textContent ?? '';

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  Element.prototype.scrollIntoView = vi.fn();
  const stored = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: vi.fn((key: string) => stored.get(key) ?? null),
    setItem: vi.fn((key: string, value: string) => stored.set(key, value)),
  });
  style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  style.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

it('lists the providers again, past the cache, and shows a new model with the selection kept', async () => {
  vi.mocked(backend).mockResolvedValueOnce(listed);
  await open(['refresh_models'], configFor('one'));
  expect(options().some((text) => text.includes('fable-5.2'))).toBe(false);
  const button = refresh();
  const box = () => {
    const { width, height } = getComputedStyle(button);
    return [width, height];
  };
  const idle = box();
  // A square as tall as the buttons beside it (style.css), whether or not it is busy.
  expect(idle).toEqual(['calc(1lh + 14px)', 'auto']);
  expect(button.getAttribute('title')).toBe('Refresh models');
  const answer = deferred<ModelList>();
  vi.mocked(backend).mockReturnValueOnce(answer.promise);
  await act(async () => button.click());
  await act(async () => button.click());
  expect(vi.mocked(backend).mock.calls.slice(1)).toEqual([['models', { refresh: true }]]);
  expect(refresh()).toBe(button);
  expect(button.getAttribute('aria-busy')).toBe('true');
  expect(button.disabled).toBe(true);
  expect(box()).toEqual(idle);
  await act(async () =>
    answer.resolve({
      ...listed,
      models: [...listed.models, { id: 'fable-5.2', owner: 'anthropic', api: 'messages' }],
    }),
  );
  expect(options().some((text) => text.includes('fable-5.2'))).toBe(true);
  expect(selected()).toContain('Claude Opus 5');
  expect(container.querySelector('[role="dialog"]')).not.toBeNull();
  expect(button.getAttribute('aria-busy')).toBe('false');
  expect(box()).toEqual(idle);
});

it('shows a failed refresh as an alert in the dialog, keeping the list', async () => {
  vi.mocked(backend).mockResolvedValueOnce(listed);
  await open(['refresh_models'], configFor('two'));
  vi.mocked(backend).mockRejectedValueOnce(new Error('gateway unreachable'));
  await act(async () => refresh().click());
  const alert = container.querySelector('.palette-errors [role="alert"]');
  expect(alert?.textContent).toContain('gateway unreachable');
  expect(options().some((text) => text.includes('Claude Opus 5'))).toBe(true);
  expect(refresh().disabled).toBe(false);
});

it('disables refresh, and says why, on a daemon that cannot list models again', async () => {
  vi.mocked(backend).mockResolvedValueOnce(listed);
  await open([], configFor('three'));
  expect(refresh().disabled).toBe(true);
  expect(refresh().getAttribute('title')).toMatch(/too old/);
});

const byProvider: ModelList = {
  models: [
    { id: 'claude-opus-5', owner: 'anthropic', api: 'messages', endpoint: 'gateway' },
    { id: 'claude-sonnet-5', owner: 'anthropic', api: 'messages', endpoint: 'gateway' },
    { id: 'gemini-3', owner: 'gemini', api: 'interactions', endpoint: 'gemini' },
    { id: 'gpt-5.5', owner: 'openai', api: 'responses', endpoint: 'gateway' },
  ],
  errors: [],
};
const shows = (id: string) => !!container.querySelector(`[role="option"] strong[title="${id}"]`);

const failures: [string, ModelList, string[]][] = [
  [
    'one provider',
    {
      models: [
        { id: 'gemini-3', owner: 'gemini', api: 'interactions', endpoint: 'gemini' },
        { id: 'gemini-3.5', owner: 'gemini', api: 'interactions', endpoint: 'gemini' },
      ],
      errors: [{ endpoint: 'gateway', error: 'gateway: 503 Service Unavailable' }],
    },
    ['gateway: 503 Service Unavailable'],
  ],
  [
    'every provider',
    {
      models: [],
      errors: [
        { endpoint: 'gateway', error: 'gateway: 503 Service Unavailable' },
        { endpoint: 'gemini', error: 'gemini: quota exceeded' },
      ],
    },
    ['gateway: 503 Service Unavailable', 'gemini: quota exceeded'],
  ],
];

it.each(failures)(
  'keeps the models of %s a refresh failed to reach, and says so as an alert',
  async (name, answer, alerts) => {
    vi.mocked(backend).mockResolvedValueOnce(byProvider);
    await open(['refresh_models'], configFor(`partial-${name.replace(' ', '-')}`));
    for (const model of byProvider.models) expect(shows(model.id)).toBe(true);
    vi.mocked(backend).mockResolvedValueOnce(answer);
    await act(async () => refresh().click());
    const older = container.querySelector<HTMLButtonElement>('.older-models');
    if (older) await act(async () => older.click());
    for (const model of byProvider.models) expect(shows(model.id)).toBe(true);
    expect(shows('gemini-3.5')).toBe(answer.models.length > 0);
    const shown = [...container.querySelectorAll('.palette-errors [role="alert"]')].map(
      (alert) => alert.textContent ?? '',
    );
    for (const alert of alerts) expect(shown.some((text) => text.includes(alert))).toBe(true);
  },
);
