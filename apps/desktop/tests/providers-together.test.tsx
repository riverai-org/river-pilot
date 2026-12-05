// @vitest-environment jsdom
// Every kind of provider at once in the model picker: a hosted service
// signed in to, OpenRouter, a custom server, OpenAI and Anthropic keys, and
// Claude and ChatGPT sign-ins. Each lists under its own heading, favorites
// first, and one that fails or waits for a sign-in says why, once for the
// providers one sign-in adds, without keeping the others from being chosen.
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { Palette } from '../src/Palette';
import { defaultConfig, type ModelList, type ProviderConfig } from '../src/types';

vi.mock('../src/api', () => ({ backend: vi.fn() }));

const provider = (id: string, name: string, api: ProviderConfig['api']): ProviderConfig => ({
  id,
  name,
  api,
  baseUrl: `https://${id}.example/v1`,
  credential: 'none',
});

const providers = [
  provider('hosted', 'Hosted', 'responses'),
  provider('hosted-messages', 'Hosted · Messages', 'messages'),
  provider('openrouter', 'OpenRouter', 'chat'),
  provider('custom', 'My server', 'chat'),
  provider('openai', 'OpenAI', 'responses'),
  provider('anthropic', 'Anthropic', 'messages'),
  provider('claude', 'Claude', 'messages'),
  provider('chatgpt', 'ChatGPT', 'responses'),
];

const model = (providerId: string, id: string) => {
  const entry = providers.find((entry) => entry.id === providerId)!;
  return {
    id: `${providerId}/${id}`,
    model: id,
    provider: providerId,
    providerName: entry.name,
    endpoint: providerId,
    api: entry.api,
  };
};

const list: ModelList = {
  models: [
    model('openrouter', 'vendor/routed-model'),
    model('custom', 'custom-model'),
    model('openai', 'gpt-keyed'),
    model('anthropic', 'claude-keyed'),
    model('claude', 'claude-account-model'),
  ],
  // The hosted service is not live; ChatGPT is signed out.
  errors: [
    {
      endpoint: 'hosted',
      providerName: 'Hosted',
      group: 'hosted',
      groupName: 'Hosted',
      error: 'models: HTTP 503 Service Unavailable: Inference is not live yet. (not_live)',
    },
    {
      endpoint: 'hosted-messages',
      providerName: 'Hosted · Messages',
      group: 'hosted',
      groupName: 'Hosted',
      error: 'models: HTTP 503 Service Unavailable: Inference is not live yet. (not_live)',
    },
  ],
  unavailable: [
    {
      provider: 'chatgpt',
      providerName: 'ChatGPT',
      reason: 'Sign in to ChatGPT in Settings to use this provider',
    },
  ],
};

const choose = vi.fn();
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  Element.prototype.scrollIntoView = vi.fn();
  const stored = new Map<string, string>([
    ['river-pilot-favorite-models', JSON.stringify(['claude/claude-account-model'])],
  ]);
  vi.stubGlobal('localStorage', {
    getItem: vi.fn((key: string) => stored.get(key) ?? null),
    setItem: vi.fn((key: string, value: string) => stored.set(key, value)),
  });
  vi.mocked(backend).mockResolvedValue(list);
  choose.mockResolvedValue(undefined);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  await act(async () => {
    root.render(
      <Palette
        config={{ ...defaultConfig, providers }}
        current="openai/gpt-keyed"
        currentEffort="high"
        currentWindow={null}
        recent={[]}
        choose={choose}
        close={vi.fn()}
      />,
    );
  });
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

const text = (selector: string) =>
  [...container.querySelectorAll(selector)].map((element) => element.textContent);

it('lists every provider’s models under its own heading, favorites first', () => {
  expect(text('.palette-group')).toEqual([
    'Favorites',
    'OpenRouter',
    'My server',
    'OpenAI',
    'Anthropic',
  ]);
  // A favorite shows the id its provider serves, beside the provider's name.
  expect(text('[role="option"] strong')).toEqual([
    'claude-account-model',
    'vendor/routed-model',
    'custom-model',
    'gpt-keyed',
    'claude-keyed',
  ]);
  expect(text('[role="option"] small')).toEqual(['Claude']);
});

it('says why a provider lists nothing, by its name, and keeps the others choosable', async () => {
  // The providers one sign-in adds fail as one, under its name.
  expect(text('.palette-errors [role="alert"]')).toEqual([
    'Hosted: models: HTTP 503 Service Unavailable: Inference is not live yet. (not_live)',
  ]);
  // A provider waiting for a sign-in is no failure.
  expect(text('.palette-errors [role="status"]')).toEqual([
    'ChatGPT: Sign in to ChatGPT in Settings to use this provider',
  ]);
  const options = [...container.querySelectorAll<HTMLElement>('[role="option"]')];
  for (const [index, id] of [
    [1, 'openrouter/vendor/routed-model'],
    [3, 'openai/gpt-keyed'],
    [0, 'claude/claude-account-model'],
  ] as const) {
    await act(async () => options[index].click());
    await act(async () =>
      [...container.querySelectorAll('button')].find((b) => b.textContent === 'Apply')!.click(),
    );
    expect(choose).toHaveBeenLastCalledWith(id, expect.any(String), null, expect.anything());
  }
});
