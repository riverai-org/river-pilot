// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { favoriteModels, nextFavoriteModel, toggleFavoriteModel } from '../src/model-favorites';
import { groupName, modelLabel, onePerGroup, rankModels } from '../src/models';

const models: import('../src/types').ModelOption[] = [
  { id: 'alpha', provider: 'first', providerName: 'First', api: 'responses' },
  { id: 'beta', provider: 'second', providerName: 'Second', api: 'messages' },
  { id: 'gamma', provider: 'third', providerName: 'Third', api: 'responses' },
];

beforeEach(() => {
  const stored = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: vi.fn((key: string) => stored.get(key) ?? null),
    setItem: vi.fn((key: string, value: string) => stored.set(key, value)),
  });
});

afterEach(() => vi.unstubAllGlobals());

it('starts empty on an existing installation and persists ordered toggles', () => {
  localStorage.setItem('river-pilot-selected', 'existing-thread');
  expect(favoriteModels()).toEqual([]);
  expect(toggleFavoriteModel('beta')).toEqual(['beta']);
  expect(toggleFavoriteModel('alpha')).toEqual(['beta', 'alpha']);
  expect(favoriteModels()).toEqual(['beta', 'alpha']);
  expect(toggleFavoriteModel('beta')).toEqual(['alpha']);
  expect(localStorage.getItem('river-pilot-selected')).toBe('existing-thread');
});

it.each(['null', '{}', 'broken', '["alpha", 4, "alpha", "", " ", "beta"]'])(
  'loads malformed or partially valid local preferences: %s',
  (stored) => {
    localStorage.setItem('river-pilot-favorite-models', stored);
    expect(favoriteModels()).toEqual(stored.startsWith('[') ? ['alpha', 'beta'] : []);
  },
);

it('does not claim a toggle succeeded when storage fails', () => {
  toggleFavoriteModel('alpha');
  vi.mocked(localStorage.setItem).mockImplementation(() => {
    throw new Error('Storage full');
  });
  expect(() => toggleFavoriteModel('beta')).toThrow('Storage full');
  expect(favoriteModels()).toEqual(['alpha']);
});

it('cycles favorites in display order, wraps, and enters from an unstarred model', () => {
  expect(nextFavoriteModel('gamma', ['beta', 'alpha'])).toBe('beta');
  expect(nextFavoriteModel('beta', ['beta', 'alpha'])).toBe('alpha');
  expect(nextFavoriteModel('alpha', ['beta', 'alpha'])).toBe('beta');
  expect(nextFavoriteModel('alpha', ['alpha'])).toBe('alpha');
  expect(nextFavoriteModel('alpha', [])).toBeUndefined();
});

it('groups favorites before recents without duplicating catalog rows', () => {
  const rows = rankModels(models, '', ['alpha', 'gamma'], ['beta', 'alpha']);
  expect(rows.map(({ model, group }) => [model.id, group])).toEqual([
    ['beta', 'Favorites'],
    ['alpha', 'Favorites'],
    ['gamma', 'recent'],
  ]);
  expect(rankModels(models, '', ['alpha']).map(({ group }) => group)).toEqual([
    'recent',
    'Second',
    'Third',
  ]);
  // Providers list in their configured order.
  expect(
    rankModels(models, '', [], [], ['third', 'first', 'second']).map(({ model }) => model.id),
  ).toEqual(['gamma', 'alpha', 'beta']);
});

it('lists every provider under its own heading, apart from another of the same name', () => {
  const catalog: import('../src/types').ModelOption[] = [
    {
      id: 'openai/gpt-5.5',
      model: 'gpt-5.5',
      provider: 'openai',
      providerName: 'OpenAI',
      api: 'responses',
    },
    {
      id: 'openai-2/gpt-5.5',
      model: 'gpt-5.5',
      provider: 'openai-2',
      providerName: 'OpenAI',
      api: 'responses',
    },
    {
      id: 'router/vendor/m-1',
      model: 'vendor/m-1',
      provider: 'router',
      providerName: 'Router',
      api: 'chat',
    },
  ];
  const rows = rankModels(catalog, '', [], ['router/vendor/m-1'], ['openai', 'openai-2', 'router']);
  expect(rows.map(({ model, group, bare, source }) => [model.id, group, !!bare, source])).toEqual([
    // Away from its provider's heading, a model names its provider beside it.
    ['router/vendor/m-1', 'Favorites', true, 'Router'],
    ['openai/gpt-5.5', 'OpenAI (openai)', true, undefined],
    ['openai-2/gpt-5.5', 'OpenAI (openai-2)', true, undefined],
  ]);
});

/** A model `provider` lists in `group`, the providers one sign-in adds. */
function grouped(
  provider: string,
  model: string,
  api: import('../src/types').ProviderApi,
  group: string,
  groupName: string,
  providerName = groupName,
): import('../src/types').ModelOption {
  return { id: `${provider}/${model}`, model, provider, providerName, api, group, groupName };
}

it('lists one sign-in’s providers under one heading, beside the others', () => {
  const catalog = [
    grouped('keyed', 'k-1', 'responses', 'keyed', 'Keyed'),
    grouped('hosted', 'gpt-fixture', 'responses', 'hosted', 'Hosted'),
    grouped(
      'hosted-messages',
      'claude-fixture',
      'messages',
      'hosted',
      'Hosted',
      'Hosted · Messages',
    ),
    grouped(
      'hosted-interactions',
      'gemini-fixture',
      'interactions',
      'hosted',
      'Hosted',
      'Hosted · Interactions',
    ),
    // A second account of the same sign-in is a group of its own.
    grouped('hosted-2', 'gpt-fixture', 'responses', 'hosted-2', 'Hosted 2'),
    grouped('hosted-messages-2', 'claude-fixture', 'messages', 'hosted-2', 'Hosted 2'),
  ];
  const order = ['hosted', 'keyed', 'hosted-messages', 'hosted-interactions', 'hosted-2'];
  const rows = rankModels(catalog, '', ['keyed/k-1'], ['hosted-2/gpt-fixture'], order);
  expect(rows.map(({ model, group, section, bare }) => [model.id, group, section, !!bare])).toEqual(
    [
      ['hosted-2/gpt-fixture', 'Favorites', 'favorites', true],
      ['keyed/k-1', 'recent', 'recent', true],
      // In the order of the provider that leads the group, each by its own id.
      ['hosted-messages/claude-fixture', 'Hosted', 'provider:hosted', true],
      ['hosted-interactions/gemini-fixture', 'Hosted', 'provider:hosted', true],
      ['hosted/gpt-fixture', 'Hosted', 'provider:hosted', true],
      ['hosted-messages-2/claude-fixture', 'Hosted 2', 'provider:hosted-2', true],
    ],
  );
  expect(rows.slice(0, 2).map(({ source }) => source)).toEqual(['Hosted 2', 'Keyed']);
  // The heading shows once: one group, one section.
  const headings = rows.filter((row, index) => row.section !== rows[index - 1]?.section);
  expect(headings.map(({ group }) => group)).toEqual(['Favorites', 'recent', 'Hosted', 'Hosted 2']);
  // Search names each model's group beside the id its provider serves.
  expect(
    rankModels(catalog, 'claude', [], [], order).map(({ model, bare, source }) => [
      model.id,
      !!bare,
      source,
    ]),
  ).toEqual([
    ['hosted-messages/claude-fixture', true, 'Hosted'],
    ['hosted-messages-2/claude-fixture', true, 'Hosted 2'],
  ]);
});

it('keeps a group’s models apart by reference wherever two would read alike', () => {
  const catalog = [
    grouped('hosted', 'shared', 'responses', 'hosted', 'Hosted'),
    grouped('hosted-chat', 'shared', 'chat', 'hosted', 'Hosted'),
    grouped('hosted-chat', 'own', 'chat', 'hosted', 'Hosted'),
    // Served as an id that reads as another of the group's references.
    grouped('hosted-chat', 'hosted/other', 'chat', 'hosted', 'Hosted'),
    grouped('hosted', 'other', 'responses', 'hosted', 'Hosted'),
    // Another group serving the same id reads apart by its own heading.
    grouped('keyed', 'shared', 'responses', 'keyed', 'Keyed'),
  ];
  const label = ({ model, bare }: { model: { id: string; model?: string }; bare?: boolean }) =>
    bare && model.model ? model.model : model.id;
  const order = ['hosted', 'keyed'];
  const rows = rankModels(catalog, '', [], ['hosted-chat/hosted/other'], order);
  expect(rows.map((row) => [row.group, label(row), row.source])).toEqual([
    ['Favorites', 'hosted-chat/hosted/other', 'Hosted'],
    ['Hosted', 'other', undefined],
    ['Hosted', 'own', undefined],
    ['Hosted', 'hosted/shared', undefined],
    ['Hosted', 'hosted-chat/shared', undefined],
    ['Keyed', 'shared', undefined],
  ]);
  // Every label under one heading, or beside one group's name, reads apart.
  const labels = (rows: ReturnType<typeof rankModels>) =>
    rows.map((row) => `${row.group || row.source} ${label(row)}`);
  for (const shown of [labels(rows), labels(rankModels(catalog, 'o', [], [], order))])
    expect(new Set(shown).size).toBe(shown.length);
  expect(
    rankModels(catalog, 'other', [], [], order).map((row) => [label(row), row.source]),
  ).toEqual([
    ['other', 'Hosted'],
    ['hosted-chat/hosted/other', 'Hosted'],
  ]);
});

it('says once per group why its providers list nothing, under the group’s name', () => {
  const errors = [
    {
      endpoint: 'hosted',
      error: 'down',
      providerName: 'Hosted',
      group: 'hosted',
      groupName: 'Hosted',
    },
    {
      endpoint: 'hosted-messages',
      error: 'down',
      providerName: 'Hosted · Messages',
      group: 'hosted',
      groupName: 'Hosted',
    },
    {
      endpoint: 'hosted-2',
      error: 'down',
      providerName: 'Hosted 2',
      group: 'hosted-2',
      groupName: 'Hosted 2',
    },
    // An older host names no group: each provider is its own.
    { endpoint: 'old', error: 'gone', providerName: 'Old' },
    { endpoint: 'older', error: 'gone' },
  ];
  expect(
    onePerGroup(errors, (entry) => entry.endpoint).map((entry) => groupName(entry, entry.endpoint)),
  ).toEqual(['Hosted', 'Hosted 2', 'Old', 'older']);
});

it('keeps every provider apart when one’s name reads as another’s heading', () => {
  const option = (provider: string, providerName: string) => ({
    id: `${provider}/shared`,
    model: 'shared',
    provider,
    providerName,
    api: 'chat' as const,
  });
  const headings = (catalog: import('../src/types').ModelOption[]) =>
    rankModels(catalog, '', [], [], ['a', 'b', 'c']).map(({ group, section }) => [group, section]);
  expect(headings([option('a', 'Work'), option('b', 'Work (a)'), option('c', 'Work')])).toEqual([
    ['Work (a)', 'provider:a'],
    ['Work (a) (b)', 'provider:b'],
    ['Work (c)', 'provider:c'],
  ]);
  // Nor does one read as the Favorites or recents heading.
  expect(headings([option('a', 'Favorites'), option('b', 'recent'), option('c', 'c')])).toEqual([
    ['Favorites (a)', 'provider:a'],
    ['recent (b)', 'provider:b'],
    ['c', 'provider:c'],
  ]);
  // Even a provider whose id reads as one, named so, unnamed, or with no name sent.
  for (const name of ['recent', '', undefined])
    expect(
      rankModels([{ ...option('recent', ''), providerName: name }], '', [], [], ['recent']).map(
        ({ group }) => group,
      ),
    ).toEqual(['recent (recent)']);
});

it('keeps custom favorites available without a catalog and searchable without duplicates', () => {
  expect(rankModels([], '', [], ['custom']).map(({ model }) => model.id)).toEqual(['custom']);
  expect(rankModels(models, 'alp', [], ['custom', 'alpha']).map(({ model }) => model.id)).toEqual([
    'alpha',
  ]);
  expect(rankModels(models, 'cust', [], ['custom']).map(({ model }) => model.id)).toEqual([
    'custom',
  ]);
});

it('lists favorites first when searching, ahead of better-ranked matches', () => {
  const fable: import('../src/types').ModelOption[] = [
    { id: 'claude-fable-5', owner: 'anthropic', api: 'messages' },
    { id: 'claude-fable-5-1', owner: 'anthropic', api: 'messages' },
    { id: 'claude-fable-5-2', owner: 'anthropic', api: 'messages' },
  ];
  const rows = rankModels(fable, 'fabl', ['claude-fable-5-1'], ['claude-fable-5-2']);
  expect(rows.map(({ model }) => model.id)).toEqual([
    'claude-fable-5-2',
    'claude-fable-5-1',
    'claude-fable-5',
  ]);
});

it('ranks an exact model id first even under its provider', () => {
  const listed: import('../src/types').ModelOption[] = [
    { id: 'p/gpt-5.5-mini', model: 'gpt-5.5-mini', provider: 'p', api: 'chat' },
    { id: 'p/gpt-5.5', model: 'gpt-5.5', provider: 'p', api: 'chat' },
  ];
  expect(rankModels(listed, 'gpt-5.5', ['p/gpt-5.5-mini'])[0].model.id).toBe('p/gpt-5.5');
});

it('labels a model on its own by the id its provider serves and its group’s name', () => {
  const list = {
    models: [
      grouped('hosted', 'ep-1/glm53', 'responses', 'hosted', 'Hosted'),
      grouped(
        'hosted-messages',
        'claude-fixture',
        'messages',
        'hosted',
        'Hosted',
        'Hosted · Messages',
      ),
      grouped('hosted', 'shared', 'responses', 'hosted', 'Hosted'),
      grouped('hosted-messages', 'shared', 'messages', 'hosted', 'Hosted'),
      // An older host names no group: the provider's own name.
      { id: 'old/m-1', model: 'm-1', provider: 'old', providerName: 'Old', api: 'chat' as const },
    ],
    errors: [],
  };
  expect(modelLabel(list, 'hosted/ep-1/glm53')).toBe('ep-1/glm53 · Hosted');
  expect(modelLabel(list, 'hosted-messages/claude-fixture')).toBe('claude-fixture · Hosted');
  expect(modelLabel(list, 'old/m-1')).toBe('m-1 · Old');
  // Two of a group's providers serving one id, an unlisted model, or no list yet: the reference.
  expect(modelLabel(list, 'hosted/shared')).toBe('hosted/shared');
  expect(modelLabel(list, 'gone/model')).toBe('gone/model');
  expect(modelLabel(undefined, 'hosted/ep-1/glm53')).toBe('hosted/ep-1/glm53');
  // Two accounts named alike read apart as their picker headings do.
  const accounts = {
    models: [
      grouped('hosted', 'm', 'responses', 'hosted', 'Hosted'),
      grouped('hosted-2', 'm', 'responses', 'hosted-2', 'Hosted'),
      // Served as an id that reads as another model's reference in its group.
      grouped('hosted-2', 'hosted-2/m', 'responses', 'hosted-2', 'Hosted'),
    ],
    errors: [],
  };
  expect(modelLabel(accounts, 'hosted/m')).toBe('m · Hosted (hosted)');
  expect(modelLabel(accounts, 'hosted-2/hosted-2/m')).toBe('hosted-2/hosted-2/m');
});
