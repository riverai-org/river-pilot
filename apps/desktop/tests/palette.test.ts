import { describe, expect, it } from 'vitest';
import { modelWindow, windowChoices } from '../src/Palette';
import {
  modelEffort,
  modelEfforts,
  newestFirst,
  rememberEfforts,
  threadContextWindow,
} from '../src/models';
import { defaultConfig } from '../src/types';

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
    expect(windowChoices(config, 'gpt-6-astra')).toEqual([1_000_000, 272_000]);
    expect(modelWindow(config, 'gpt-6-astra')).toBe(1_000_000);
    expect(windowChoices(config, 'gpt-6-other')).toEqual([800_000, 1_000_000]);
    expect(windowChoices(config, 'gpt-5.5')).toEqual([500_000, 300_000]);
    expect(windowChoices(config, 'unknown')).toEqual([200_000, 1_000_000]);
    expect(windowChoices(defaultConfig, 'gemini-4-argon')).toEqual([1_048_576]);
    expect(windowChoices(defaultConfig, 'gemini-4-neon')).toEqual([1_000_000, 200_000]);
    expect(windowChoices(defaultConfig, 'gemini-3.8-flash')).toEqual([1_000_000, 200_000]);
  });

  it('prefers canonical selection, then legacy window, then the model default', () => {
    expect(threadContextWindow({ contextWindow: 1_000_000, window: 272_000 })).toBe(1_000_000);
    expect(threadContextWindow({ contextWindow: null, window: 272_000 })).toBe(272_000);
    expect(threadContextWindow({ contextWindow: null, window: 0 })).toBeNull();
  });
});

describe('modelWindow', () => {
  it('prefers an exact id, then the longest prefix, then 200K', () => {
    expect(modelWindow(defaultConfig, 'gpt-5.5')).toBe(400_000);
    expect(modelWindow(defaultConfig, 'gpt-6-astra')).toBe(272_000);
    expect(modelWindow(defaultConfig, 'claude-opus-5-5')).toBe(1_000_000);
    expect(modelWindow(defaultConfig, 'claude-haiku-4-5-20251001')).toBe(200_000);
    expect(modelWindow(defaultConfig, 'kimi-k2')).toBe(200_000);
    expect(modelWindow(defaultConfig, 'muse-wonder-1.0')).toBe(1_048_576);
    expect(modelWindow(defaultConfig, 'gemini-4-argon')).toBe(1_048_576);
    expect(modelWindow(defaultConfig, 'gemini-unknown')).toBe(200_000);
  });
});
