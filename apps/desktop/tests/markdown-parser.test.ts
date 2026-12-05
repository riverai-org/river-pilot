import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { Root } from 'hast';

const tree: Root = { type: 'root', children: [{ type: 'text', value: 'Parsed' }] };
const workers: FixtureWorker[] = [];
class FixtureWorker {
  onmessage: ((event: MessageEvent) => void) | null = null;
  onerror: ((event: ErrorEvent) => void) | null = null;
  onmessageerror: (() => void) | null = null;
  postMessage = vi.fn();
  terminate = vi.fn();
  constructor() {
    workers.push(this);
  }
  respond(data: unknown) {
    this.onmessage?.({ data } as MessageEvent);
  }
}

beforeEach(() => {
  vi.resetModules();
  vi.useFakeTimers();
  workers.length = 0;
  vi.stubGlobal('Worker', FixtureWorker);
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it('uses one worker with one in-flight parse and skips cancelled queued documents', async () => {
  const { parseDocumentMarkdown } = await import('../src/markdownParser');
  const first = parseDocumentMarkdown('First', () => true);
  let active = true;
  const cancelled = parseDocumentMarkdown('Superseded', () => active);
  const latest = parseDocumentMarkdown('Latest', () => true);
  await vi.advanceTimersByTimeAsync(0);
  expect(workers).toHaveLength(1);
  expect(workers[0].postMessage).toHaveBeenCalledExactlyOnceWith('First');
  active = false;
  workers[0].respond({ tree });
  expect(await first).toEqual(tree);
  expect(await cancelled).toBeUndefined();
  await vi.advanceTimersByTimeAsync(0);
  expect(workers[0].postMessage.mock.calls).toEqual([['First'], ['Latest']]);
  workers[0].respond({ tree });
  expect(await latest).toEqual(tree);
  expect(vi.getTimerCount()).toBe(0);
});

it('keeps a bounded cache of recently viewed documents without reparsing them', async () => {
  const { parseDocumentMarkdown, cachedDocumentMarkdown } = await import('../src/markdownParser');
  for (let index = 0; index < 8; index++) {
    const result = parseDocumentMarkdown(`Plan ${index}`, () => true);
    await vi.advanceTimersByTimeAsync(0);
    workers[0].respond({ tree });
    await result;
  }
  expect(await parseDocumentMarkdown('Plan 0', () => true)).toEqual(tree);
  expect(workers[0].postMessage).toHaveBeenCalledTimes(8);
  const latest = parseDocumentMarkdown('Plan 8', () => true);
  await vi.advanceTimersByTimeAsync(0);
  workers[0].respond({ tree });
  await latest;
  expect(cachedDocumentMarkdown('Plan 0')).toEqual(tree);
  expect(cachedDocumentMarkdown('Plan 1')).toBeUndefined();
  expect(cachedDocumentMarkdown('Plan 8')).toEqual(tree);
});

it('reports parser errors without blocking later documents', async () => {
  const { parseDocumentMarkdown } = await import('../src/markdownParser');
  const failed = expect(parseDocumentMarkdown('Broken', () => true)).rejects.toThrow(
    'Invalid Markdown',
  );
  const next = parseDocumentMarkdown('Next', () => true);
  await vi.advanceTimersByTimeAsync(0);
  workers[0].respond({ error: 'Invalid Markdown' });
  await failed;
  await vi.advanceTimersByTimeAsync(0);
  workers[0].respond({ tree });
  expect(await next).toEqual(tree);
  expect(workers).toHaveLength(1);
});

it.each(['timeout', 'error', 'decode'] as const)(
  'restarts the worker after %s and serves queued work',
  async (failure) => {
    const { parseDocumentMarkdown } = await import('../src/markdownParser');
    const failed = expect(parseDocumentMarkdown('Broken', () => true)).rejects.toThrow();
    const next = parseDocumentMarkdown('Next', () => true);
    await vi.advanceTimersByTimeAsync(0);
    if (failure === 'timeout') await vi.advanceTimersByTimeAsync(15_000);
    else if (failure === 'error') workers[0].onerror?.({ message: 'Worker crashed' } as ErrorEvent);
    else workers[0].onmessageerror?.();
    await failed;
    await vi.advanceTimersByTimeAsync(0);
    expect(workers[0].terminate).toHaveBeenCalledOnce();
    expect(workers).toHaveLength(2);
    expect(workers[1].postMessage).toHaveBeenCalledExactlyOnceWith('Next');
    workers[1].respond({ tree });
    expect(await next).toEqual(tree);
    expect(vi.getTimerCount()).toBe(0);
  },
);

it('reports worker startup and message-send failures without silently parsing on the UI thread', async () => {
  const { parseDocumentMarkdown } = await import('../src/markdownParser');
  vi.stubGlobal(
    'Worker',
    class {
      constructor() {
        throw new Error('Worker unavailable');
      }
    },
  );
  await expect(parseDocumentMarkdown('Plan', () => true)).rejects.toThrow('Worker unavailable');
  vi.stubGlobal(
    'Worker',
    class extends FixtureWorker {
      postMessage = vi.fn(() => {
        throw new Error('Message could not be cloned');
      });
    },
  );
  await expect(parseDocumentMarkdown('Plan', () => true)).rejects.toThrow(
    'Could not send Markdown',
  );
  expect(workers[0].terminate).toHaveBeenCalledOnce();
  expect(vi.getTimerCount()).toBe(0);
});
