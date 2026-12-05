import { expect, it } from 'vitest';
import { applyTranscriptEvent, createTranscriptCache } from '../src/transcripts';
import type { Item } from '../src/types';

function history(threadId: string, count: number): Item[] {
  return Array.from({ length: count }, (_, seq) => ({
    id: `${threadId}-${seq}`,
    seq,
    threadId,
    kind: 'assistant',
    state: 'running',
    text: `${seq}: ${'x'.repeat(2048)}`,
  }));
}

it('measures retained history after visiting twenty large threads, bounded by the budget', async () => {
  const threads = Array.from({ length: 20 }, (_, index) => `thread-${index}`);
  const budget = { threads: 64, bytes: 16 * 1024 * 1024 };
  const cache = createTranscriptCache(
    async (threadId) => ({
      threadId,
      items: history(threadId, 2000),
      before: null,
    }),
    budget,
  );
  let stop: (() => void) | undefined;
  for (const threadId of threads) {
    stop?.();
    await Promise.resolve();
    stop = cache.subscribe(threadId, () => {});
    await cache.ensure(threadId);
    expect(cache.get(threadId).items).toHaveLength(2000);
  }
  const retained = () => {
    const items = threads.flatMap((threadId) => cache.get(threadId).items);
    return {
      items: items.length,
      textBytes: items.reduce((bytes, item) => bytes + item.text.length, 0),
      warmThreads: threads.filter((threadId) => cache.get(threadId).loaded).length,
    };
  };
  const selected = retained();
  stop?.();
  await Promise.resolve();
  const unmounted = retained();
  // The selected thread is always whole; idle threads stay warm up to the
  // byte budget, most recently visited first, so a return is instant.
  expect(selected.items).toBeGreaterThanOrEqual(2000);
  expect(unmounted.textBytes).toBeLessThanOrEqual(budget.bytes);
  expect(unmounted.warmThreads).toBeGreaterThan(0);
  expect(cache.get('thread-19').loaded).toBe(true);
  expect(cache.get('thread-0').loaded).toBe(false);
  console.log(
    JSON.stringify({
      fixture: '20 threads × 2000 items × 2048 text characters, 16 MiB budget',
      selected,
      unmounted,
    }),
  );
});

it('measures two hundred streaming updates in a ten-thousand-item history', () => {
  const samples: number[] = [];
  for (let sample = 0; sample < 6; sample++) {
    let items = history('stream', 10_000);
    const unchanged = items[0];
    const started = performance.now();
    for (let update = 0; update < 200; update++) {
      items = applyTranscriptEvent(items, {
        kind: 'item',
        threadId: 'stream',
        item: { ...items[items.length - 1], text: `Streaming update ${update}` },
      });
    }
    const elapsed = performance.now() - started;
    if (sample > 0) samples.push(elapsed);
    expect(items[0]).toBe(unchanged);
    expect(items[items.length - 1].text).toBe('Streaming update 199');
  }
  console.log(
    JSON.stringify({ fixture: '200 streaming updates × 10000 items', milliseconds: samples }),
  );
});
