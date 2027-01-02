import { describe, expect, it } from 'vitest';
import { modelWindow, windowChoices, windowProviders } from '../src/Palette';
import {
  modelEffort,
  modelName,
  rankModels,
  modelEfforts,
  newestFirst,
  olderModels,
  rememberEfforts,
  threadContextWindow,
} from '../src/models';
import { defaultConfig, type Config, type ModelList } from '../src/types';

it('finds a catalog entry by display name or exact reference without changing its ID', () => {
  const id = 'hosted/claude-fable-5-2';
  const models: ModelList['models'] = [{ id, model: 'claude-fable-5-2', api: 'messages' }];
  for (const query of ['Claude Fable 5.2', id]) {
    expect(rankModels(models, query, [])[0]?.model.id).toBe(id);
  }
  expect(modelName('deepseek-ai/DeepSeek-V4.1-Flash')).toBe('DeepSeek V4.1 Flash');
  expect(modelName('moonshotai/Kimi-K3.1-Pro')).toBe('Kimi 3.1 Pro');
  expect(modelName('private/model-5-2')).toBe('private/model-5-2');
});

it('never folds a smaller model under a larger one: a parameter count is not a version', () => {
  const ids = [
    'a/Qwen3-8B',
    'a/Qwen3-32B',
    'a/gpt-oss-20b',
    'a/gpt-oss-120b',
    'a/Llama-3.1-8B-Instruct',
    'a/Llama-3.1-70B-Instruct',
    // A version of one size still folds under the next.
    'a/Llama-3.0-8B-Instruct',
  ];
  const models = ids.map((id) => ({ id, model: id.slice(2), provider: 'a', api: 'chat' as const }));
  const older = new Set(['a/Llama-3.0-8B-Instruct']);
  expect(olderModels(models)).toEqual(older);
  expect(olderModels(models.reverse())).toEqual(older);
});

it('compares versions only within the same provider and variant, independent of list order', () => {
  const ids = [
    'a/opus-4-5-20251101',
    'a/opus-4-6',
    'a/chat-5.9',
    'a/chat-5.10',
    'a/chat-5.9-mini',
    'b/chat-5.9',
    'a/solo-2025-10-01',
    'a/solo-2026-01-01',
  ];
  const models = ids.map((id) => ({ id, api: 'chat' as const }));
  const older = new Set(['a/opus-4-5-20251101', 'a/chat-5.9', 'a/solo-2025-10-01']);
  expect(olderModels(models)).toEqual(older);
  expect(olderModels(models.reverse())).toEqual(older);
});

/** This computer's providers, as a thread here reads its model by them. */
const here = windowProviders(defaultConfig, undefined, undefined);

it('offers the efforts each listed model takes and the common four otherwise', () => {
  rememberEfforts([
    { id: 'wide/model', api: 'responses', efforts: ['minimal', 'low', 'high', 'max'] },
    { id: 'narrow/model', api: 'interactions', efforts: ['low', 'medium'] },
    { id: 'plain/model', api: 'chat', efforts: [] },
  ]);
  expect(modelEfforts('wide/model')).toEqual(['minimal', 'low', 'high', 'max']);
  expect(modelEffort('wide/model', 'max')).toBe('max');
  expect(modelEffort('wide/model', 'medium')).toBe('high');
  // Without high, the highest it takes.
  expect(modelEffort('narrow/model', 'xhigh')).toBe('medium');
  // A model that takes none offers none and leaves the effort as it was.
  expect(modelEfforts('plain/model')).toEqual([]);
  expect(modelEffort('plain/model', 'xhigh')).toBe('xhigh');
  expect(modelEfforts('unlisted')).toEqual(['low', 'medium', 'high', 'xhigh']);
  expect(modelEffort('unlisted', 'max')).toBe('high');
});

describe('newestFirst', () => {
  it('orders a family newest first with the bare id before its variants', () => {
    const ids = [
      'gpt-5-mini',
      'gpt-5.1',
      'gpt-5.5-pro',
      'gpt-5.5',
      'gpt-5.4-mini',
      'gpt-5.6-terra',
      'gpt-5.6-luna',
      'gpt-5',
      'o3-mini',
      'o4-mini',
      'o3',
      'gpt-4o',
      'gpt-4.1',
    ];
    expect([...ids].sort(newestFirst)).toEqual([
      'gpt-5.6-luna',
      'gpt-5.6-terra',
      'gpt-5.5',
      'gpt-5.5-pro',
      'gpt-5.4-mini',
      'gpt-5.1',
      'gpt-5',
      'gpt-5-mini',
      'gpt-4.1',
      'gpt-4o',
      'o4-mini',
      'o3',
      'o3-mini',
    ]);
  });

  it('orders claude generations newest first', () => {
    expect(
      [
        'claude-opus-4-6',
        'claude-sonnet-5',
        'claude-opus-5-5',
        'claude-opus-5',
        'claude-haiku-4-5',
      ].sort(newestFirst),
    ).toEqual([
      'claude-haiku-4-5',
      'claude-opus-5-5',
      'claude-opus-5',
      'claude-opus-4-6',
      'claude-sonnet-5',
    ]);
  });
});

describe('context window tiers', () => {
  it('preserves the configured order and takes the first tier as default', () => {
    const config = {
      ...defaultConfig,
      models: {
        'gpt-*': { contextWindows: [500_000, 300_000], windows: {} },
        'gpt-6-*': { contextWindows: [800_000, 1_000_000], windows: {} },
        'gpt-6-astra': { contextWindows: [1_000_000, 272_000], windows: {} },
      },
    };
    expect(windowChoices(config, 'gpt-6-astra', here)).toEqual([1_000_000, 272_000]);
    expect(modelWindow(config, 'gpt-6-astra', here)).toBe(1_000_000);
    expect(windowChoices(config, 'gpt-6-other', here)).toEqual([800_000, 1_000_000]);
    expect(windowChoices(config, 'gpt-5.5', here)).toEqual([500_000, 300_000]);
    expect(windowChoices(config, 'unknown', here)).toEqual([200_000, 1_000_000]);
    expect(windowChoices(defaultConfig, 'gemini-4-argon', here)).toEqual([1_048_576]);
    expect(windowChoices(defaultConfig, 'gemini-4-neon', here)).toEqual([1_000_000, 200_000]);
    expect(windowChoices(defaultConfig, 'gemini-helium', here)).toEqual([1_000_000, 200_000]);
    expect(windowChoices(defaultConfig, 'gemini-3.8-flash', here)).toEqual([1_000_000, 200_000]);
  });

  it('prefers canonical selection, then legacy window, then the model default', () => {
    expect(threadContextWindow({ contextWindow: 1_000_000, window: 272_000 })).toBe(1_000_000);
    expect(threadContextWindow({ contextWindow: null, window: 272_000 })).toBe(272_000);
    expect(threadContextWindow({ contextWindow: null, window: 0 })).toBeNull();
  });
});

describe('modelWindow', () => {
  it('prefers an exact id, then the longest prefix, then 200K', () => {
    expect(modelWindow(defaultConfig, 'gpt-5.5', here)).toBe(400_000);
    expect(modelWindow(defaultConfig, 'gpt-6-astra', here)).toBe(272_000);
    expect(modelWindow(defaultConfig, 'claude-opus-5-5', here)).toBe(1_000_000);
    expect(modelWindow(defaultConfig, 'claude-haiku-4-5-20251001', here)).toBe(200_000);
    expect(modelWindow(defaultConfig, 'kimi-k2', here)).toBe(200_000);
    expect(modelWindow(defaultConfig, 'muse-wonder-1.0', here)).toBe(1_048_576);
    expect(modelWindow(defaultConfig, 'gemini-4-argon', here)).toBe(1_048_576);
    expect(modelWindow(defaultConfig, 'gemini-unknown', here)).toBe(200_000);
  });
});

describe('context windows on the host that runs the thread', () => {
  /** This computer: signed in to ChatGPT alone. */
  const mac: Config = {
    ...defaultConfig,
    models: {
      ...defaultConfig.models,
      'moonshotai/Kimi-K3.1-Pro': { contextWindows: [200_000, 1_000_000], windows: {} },
      // What the id alone would read as, were the namespace stripped.
      'Kimi-*': { contextWindows: [262_144], windows: {} },
    },
    providers: [
      { id: 'chatgpt', api: 'responses', baseUrl: 'https://chatgpt.example', credential: 'none' },
    ],
  };
  /** A linked host with Gemini and Anthropic providers, by its model list. */
  const devbox: ModelList = { models: [], errors: [], providers: ['gemini', 'anthropic'] };
  const linked = windowProviders(mac, 'devbox-host', devbox);
  /** The same host before this window has loaded its list. */
  const unlisted = windowProviders(mac, 'devbox-host', undefined);

  it('reads a provider-prefixed reference by the linked host’s providers, not this computer’s', () => {
    expect(linked).toEqual(['gemini', 'anthropic']);
    for (const providers of [linked, unlisted]) {
      expect(windowChoices(mac, 'gemini/gemini-4-carbon', providers)).toEqual([1_000_000, 200_000]);
      expect(modelWindow(mac, 'gemini/gemini-4-carbon', providers)).toBe(1_000_000);
      expect(windowChoices(mac, 'anthropic/claude-opus-5-5', providers)).toEqual([1_000_000]);
    }
    // A host without the reference's provider reads it whole, as its daemon does.
    const elsewhere = windowProviders(mac, 'vm-host', { ...devbox, providers: ['hosted'] });
    expect(windowChoices(mac, 'gemini/gemini-4-carbon', elsewhere)).toEqual([200_000, 1_000_000]);
  });

  it('keeps a reference’s tiers when an older host’s list does not name every provider', () => {
    // A host from before its list named its providers: one that listed no
    // model, as its Gemini provider here, is left out, so the list says
    // nothing of which providers the host lacks.
    const legacy: ModelList = {
      models: [{ id: 'anthropic/claude-opus-5-5', provider: 'anthropic', api: 'messages' }],
      errors: [],
    };
    for (const list of [legacy, { models: [], errors: [] }]) {
      const providers = windowProviders(mac, 'devbox-host', list);
      expect(providers).toBeNull();
      // As before the list loaded.
      expect(windowChoices(mac, 'gemini/gemini-4-carbon', providers)).toEqual(
        windowChoices(mac, 'gemini/gemini-4-carbon', unlisted),
      );
      expect(modelWindow(mac, 'gemini/gemini-4-carbon', providers)).toBe(1_000_000);
    }
  });

  it('reads a thread here by this computer’s providers', () => {
    const own = windowProviders(mac, undefined, devbox);
    expect(own).toEqual(['chatgpt']);
    expect(windowChoices(mac, 'chatgpt/gpt-6.2-astra', own)).toEqual([272_000, 1_000_000]);
    expect(modelWindow(mac, 'claude-opus-5-5', own)).toBe(1_000_000);
    // No Gemini provider here: this computer's daemon reads the reference whole.
    expect(windowChoices(mac, 'gemini/gemini-4-carbon', own)).toEqual([200_000, 1_000_000]);
  });

  it('keeps an exact key for a reference whose prefix names no provider', () => {
    for (const providers of [linked, unlisted, windowProviders(mac, undefined, undefined)]) {
      expect(windowChoices(mac, 'moonshotai/Kimi-K3.1-Pro', providers)).toEqual([
        200_000, 1_000_000,
      ]);
    }
    // Served by a provider, the id after it is the exact key.
    expect(windowChoices(mac, 'gateway/moonshotai/Kimi-K3.1-Pro', ['gateway'])).toEqual([
      200_000, 1_000_000,
    ]);
    // A namespace no provider there has is never stripped once the host's providers are known.
    expect(windowChoices(mac, 'moonshotai/Kimi-K3.2', linked)).toEqual([200_000, 1_000_000]);
  });
});
