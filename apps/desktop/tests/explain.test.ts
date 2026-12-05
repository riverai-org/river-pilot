import { expect, it, vi } from 'vitest';

const submit = vi.hoisted(() =>
  vi.fn((sent: { id: string; prompt: string }) => new Promise<void>(() => sent)),
);
vi.mock('../src/outbox', () => ({ submit, submitAnswer: vi.fn() }));
vi.mock('../src/api', () => ({}));
vi.mock('../src/compose', () => ({ launchCommitted: () => Promise.resolve() }));

import { localActions } from '../src/hooks';

it('sends each Explain as its own message, also while an earlier one is still saving', async () => {
  void localActions.explain('thread', 'first');
  void localActions.explain('thread', 'second');
  await Promise.resolve();
  await Promise.resolve();
  expect(submit.mock.calls.map(([sent]) => sent.prompt)).toEqual(['first', 'second']);
  const ids = submit.mock.calls.map(([sent]) => sent.id);
  expect(new Set(ids).size).toBe(2);
});
