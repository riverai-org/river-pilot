import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_BUDGET,
  applyTranscriptEvent,
  createTranscriptCache,
  rereadStale,
  itemSize,
  mergeItems,
  shouldStartupPrefetch,
  type TranscriptPage,
} from '../src/transcripts';
import { applyMetadataEvent } from '../src/state';
import type { Changes } from '../src/rows';
import type { Item, RuntimeEvent, Snapshot, Thread } from '../src/types';

function item(seq: number, patch: Partial<Item> = {}): Item {
  return {
    id: `item-${seq}`,
    seq,
    threadId: 'a',
    kind: 'assistant',
    state: 'complete',
    text: `Message ${seq}`,
    ...patch,
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}

const page = (items: Item[], before: number | null = null, threadId = 'a'): TranscriptPage => ({
  threadId,
  items,
  before,
});

const changes = (items: Item[], deletedItems: Changes['deletedItems'] = []): Changes => ({
  threads: [],
  deletedThreads: [],
  items,
  deletedItems,
  queued: [],
  events: [],
  touched: new Map(),
});

afterEach(() => vi.useRealTimers());

describe('transcript cache', () => {
  it('promotes background prose to a visible reply without moving it past later calls', () => {
    const prose = item(1, { display: 'background' });
    const call = item(2, { kind: 'tool', state: 'running' });
    const promoted = applyTranscriptEvent([prose, call], {
      kind: 'reply',
      threadId: 'a',
      human: true,
      itemId: prose.id,
    });
    expect(promoted).toEqual([{ ...prose, reply: true, display: 'reply' }, call]);
  });
  it("drops a peer thread's cached control the snapshot no longer lists, and only for the threads named", async () => {
    const control = (threadId: string, seq: number) =>
      item(seq, { id: `alert-${threadId}`, threadId, kind: 'system', state: 'pending' });
    const cache = createTranscriptCache(async (threadId) =>
      page([control(threadId, 1), item(2, { threadId })], null, threadId),
    );
    await cache.ensure('peer');
    await cache.ensure('local');
    cache.reconcileControls(['peer'], []);
    expect(cache.get('peer').items.map((entry) => entry.id)).toEqual(['item-2']);
    expect(cache.get('local').items.map((entry) => entry.id)).toEqual(['alert-local', 'item-2']);
    cache.reconcileControls(['local'], [control('local', 1)]);
    expect(cache.get('local').items.map((entry) => entry.id)).toEqual(['alert-local', 'item-2']);
  });
  it("adds a peer thread's control the snapshot lists that the cached pages lack, kept over a page read meanwhile", async () => {
    const latest = deferred<TranscriptPage>();
    const fetch = vi
      .fn<(threadId: string) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page([item(500, { threadId: 'peer' })], 400, 'peer'))
      .mockReturnValueOnce(latest.promise);
    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    // Asked while the window was away, before the page the window reads again.
    const asked = item(450, { id: 'asked', threadId: 'peer', kind: 'question', state: 'pending' });
    cache.reread(['peer']);
    cache.reconcileControls(['peer'], [asked]);
    expect(cache.get('peer').items.map((entry) => entry.id)).toEqual(['asked', 'item-500']);
    latest.resolve(page([item(700, { threadId: 'peer' })], 650, 'peer'));
    await vi.waitFor(() => expect(cache.get('peer').loading).toBe(false));
    expect(cache.get('peer').items.map((entry) => entry.id)).toContain('asked');
    // Answered since: the transcript's own copy decides.
    cache.apply({ kind: 'item', threadId: 'peer', item: { ...asked, state: 'resolved' } });
    cache.reconcileControls(['peer'], [asked]);
    expect(cache.get('peer').items.find((entry) => entry.id === 'asked')?.state).toBe('resolved');
    stop();
  });
  it('keeps out a control a later snapshot no longer lists, over a page read during both', async () => {
    const latest = deferred<TranscriptPage>();
    const fetch = vi
      .fn<(threadId: string) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page([item(500, { threadId: 'peer' })], 400, 'peer'))
      .mockReturnValueOnce(latest.promise);
    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    const asked = item(450, { id: 'asked', threadId: 'peer', kind: 'question', state: 'pending' });
    cache.reread(['peer']);
    cache.reconcileControls(['peer'], [asked]);
    // Dismissed before the page lands: the next snapshot lists nothing open.
    cache.reconcileControls(['peer'], []);
    expect(cache.get('peer').items.map((entry) => entry.id)).toEqual(['item-500']);
    latest.resolve(page([item(700, { threadId: 'peer' })], 650, 'peer'));
    await vi.waitFor(() =>
      expect(cache.get('peer').items.map((entry) => entry.id)).toEqual(['item-500', 'item-700']),
    );
    stop();
  });
  it('keeps out a control a later snapshot no longer lists, before the first page lands', async () => {
    const first = deferred<TranscriptPage>();
    const cache = createTranscriptCache(() => first.promise);
    const loaded = cache.ensure('peer');
    const asked = item(450, { id: 'asked', threadId: 'peer', kind: 'question', state: 'pending' });
    cache.reconcileControls(['peer'], [asked]);
    cache.reconcileControls(['peer'], []);
    first.resolve(page([item(500, { threadId: 'peer' })], 400, 'peer'));
    await loaded;
    expect(cache.get('peer').items.map((entry) => entry.id)).toEqual(['item-500']);
  });
  it('adds a control to a thread created here before its host confirms it, kept once its first page lands', async () => {
    const asked = item(450, { id: 'asked', threadId: 'new', kind: 'question', state: 'pending' });
    const first = deferred<TranscriptPage>();
    const fetch = vi.fn(() => first.promise);
    const cache = createTranscriptCache(fetch, { threads: 0, bytes: 0 });
    cache.created('new');
    cache.reconcileControls(['new'], [asked]);
    await Promise.resolve();
    // Held: nothing reads it, and a zero budget evicts nothing held.
    expect(fetch).not.toHaveBeenCalled();
    expect(cache.get('new').items.map((entry) => entry.id)).toEqual(['asked']);
    // Shown and confirmed, the window reads it again from its host.
    cache.subscribe('new', vi.fn());
    cache.confirmed('new');
    cache.reread(['new']);
    expect(fetch).toHaveBeenCalledOnce();
    // The host's first page lists the same control: it is there once.
    first.resolve(page([asked, item(500, { threadId: 'new' })], null, 'new'));
    await vi.waitFor(() => expect(cache.get('new').loading).toBe(false));
    expect(cache.get('new').items.map((entry) => entry.id)).toEqual(['asked', 'item-500']);
    // Dismissed since: the next snapshot lists nothing open.
    cache.reconcileControls(['new'], []);
    expect(cache.get('new').items.map((entry) => entry.id)).toEqual(['item-500']);
  });
  it('retains explicit notification messages once without changing thread metadata', async () => {
    const initial = item(1);
    const message = item(2);
    const cache = createTranscriptCache(async () => page([initial]));
    await cache.ensure('a');
    const event = { kind: 'notification' as const, threadId: 'a', item: message };
    cache.apply(event);
    cache.apply(event);
    cache.apply({ kind: 'reply', threadId: 'a' });
    expect(cache.get('a').items).toEqual([initial, message]);
    const metadata: Snapshot = { threads: [], items: [], queued: [], alerts: {}, activity: {} };
    expect(applyMetadataEvent(metadata, event)).toBe(metadata);
  });
  it.each(['pending', 'loaded'])(
    'seeds off-page controls into a %s startup prefetch',
    async (state) => {
      const response = deferred<TranscriptPage>();
      const fetch = vi.fn(() => response.promise);
      const cache = createTranscriptCache(fetch);
      const initial = cache.ensure('a');
      if (state === 'loaded') {
        response.resolve(page([item(100)], 100));
        await initial;
      }
      const question = item(1, { kind: 'question', state: 'pending' });
      const seeded = cache.ensure('a', [question]);
      expect(cache.get('a').items).toContainEqual(question);
      cache.apply({ kind: 'item', threadId: 'a', item: { ...question, state: 'resolved' } });
      response.resolve(page([item(100)], 100));
      await seeded;
      await cache.ensure('a', [question]);
      expect(fetch).toHaveBeenCalledOnce();
      expect(cache.get('a').items.map(({ id, state }) => [id, state])).toEqual([
        [question.id, 'resolved'],
        ['item-100', 'complete'],
      ]);
      expect(cache.get('a').before).toBe(100);
    },
  );
  it('merges related questions without moving the history cursor or duplicating older pages', async () => {
    const question = item(1, { kind: 'question', state: 'resolved' });
    const fetch = vi
      .fn()
      .mockResolvedValueOnce({
        ...page([item(102, { kind: 'user', answerTo: question.id })], 102),
        related: [question],
      })
      .mockResolvedValueOnce(page([question, item(2)], null));
    const cache = createTranscriptCache(fetch);
    await cache.ensure('a');
    expect(cache.get('a').items.map((item) => item.id)).toEqual([question.id, 'item-102']);
    expect(cache.get('a').before).toBe(102);
    await cache.earlier('a');
    expect(fetch).toHaveBeenLastCalledWith('a', 102);
    expect(cache.get('a').items.map((item) => item.id)).toEqual([
      question.id,
      'item-2',
      'item-102',
    ]);
  });
  it('loads only requested threads and deduplicates requests and cached selections', async () => {
    const response = deferred<TranscriptPage>();
    const fetch = vi.fn(() => response.promise);
    const cache = createTranscriptCache(fetch);
    cache.apply({
      kind: 'item',
      threadId: 'background',
      item: item(1, { threadId: 'background' }),
    });
    expect(cache.get('background').items).toEqual([]);
    const first = cache.ensure('a');
    expect(cache.ensure('a')).toBe(first);
    expect(cache.get('a')).toMatchObject({ loading: true, loaded: false });
    response.resolve(page([item(1)]));
    await first;
    const loaded = cache.get('a');
    await cache.ensure('a');
    expect(cache.get('a')).toBe(loaded);
    expect(fetch).toHaveBeenCalledExactlyOnceWith('a', undefined);
    expect(cache.get('background').loaded).toBe(false);
  });

  it('preserves newer streamed versions and puts concurrent messages in sequence order', async () => {
    const response = deferred<TranscriptPage>();
    const cache = createTranscriptCache(() => response.promise);
    const request = cache.ensure('a');
    cache.apply({
      kind: 'item',
      threadId: 'a',
      item: item(3, { state: 'running', text: 'Partial' }),
    });
    cache.apply({ kind: 'item', threadId: 'a', item: item(4) });
    cache.apply({ kind: 'item', threadId: 'a', item: item(3, { text: 'Finished' }) });
    response.resolve(page([item(1), item(2), item(3, { state: 'running', text: 'Old' })]));
    await request;
    expect(cache.get('a').items.map((value) => value.seq)).toEqual([1, 2, 3, 4]);
    expect(cache.get('a').items[2]).toMatchObject({ text: 'Finished', state: 'complete' });
  });

  it('does not downgrade a completed page with an earlier in-flight streaming event', async () => {
    const response = deferred<TranscriptPage>();
    const cache = createTranscriptCache(() => response.promise);
    const request = cache.ensure('a');
    cache.apply({ kind: 'item', threadId: 'a', item: item(1, { state: 'running' }) });
    response.resolve(page([item(1, { text: 'Final reply' })]));
    await request;
    expect(cache.get('a').items).toEqual([item(1, { text: 'Final reply', at: undefined })]);
  });

  it('uses exclusive page cursors, deduplicates overlaps and never fetches past exhaustion', async () => {
    const fetch = vi
      .fn()
      .mockResolvedValueOnce(page([item(3), item(4)], 3))
      .mockResolvedValueOnce(page([item(1), item(2), item(3, { text: 'Stale overlapping body' })]));
    const cache = createTranscriptCache(fetch);
    await cache.ensure('a');
    const beforeCommit = vi.fn(() => {
      expect(cache.get('a').items.map((value) => value.seq)).toEqual([3, 4]);
    });
    const earlier = cache.earlier('a', beforeCommit);
    expect(cache.earlier('a')).toBe(earlier);
    await earlier;
    expect(cache.get('a').items.map((value) => value.seq)).toEqual([1, 2, 3, 4]);
    expect(cache.get('a').items[2].text).toBe(item(3).text);
    expect(fetch.mock.calls).toEqual([
      ['a', undefined],
      ['a', 3],
    ]);
    expect(beforeCommit).toHaveBeenCalledOnce();
    await cache.earlier('a');
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  it('only notifies the subscribed thread and keeps its history warm after unsubscribe', async () => {
    const fetch = vi.fn(async (threadId: string) => page([item(1, { threadId })], null, threadId));
    const cache = createTranscriptCache(fetch);
    await cache.ensure('a');
    await cache.ensure('b');
    const a = cache.get('a');
    const changed = vi.fn();
    const stop = cache.subscribe('a', changed);
    cache.apply({ kind: 'item', threadId: 'b', item: item(2, { threadId: 'b' }) });
    expect(cache.get('a')).toBe(a);
    expect(changed).not.toHaveBeenCalled();
    await cache.ensure('a');
    expect(fetch).toHaveBeenCalledTimes(2);
    cache.apply({ kind: 'item', threadId: 'a', item: item(2) });
    expect(changed).toHaveBeenCalledOnce();
    stop();
    await Promise.resolve();
    cache.apply({ kind: 'item', threadId: 'a', item: item(3) });
    expect(changed).toHaveBeenCalledOnce();
    // The page is still there for the next visit, and live events kept it current.
    expect(cache.get('a')).toMatchObject({ loaded: true, loading: false });
    expect(cache.get('a').items.map((value) => value.seq)).toEqual([1, 2, 3]);
    expect(cache.get('b').items.map((value) => value.threadId)).toEqual(['b', 'b']);
    await cache.ensure('a');
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  it('holds a thread being created as a loaded empty transcript, read from its host only once confirmed', async () => {
    const fetch = vi.fn(async (threadId: string) => page([item(1, { threadId })], null, threadId));
    const cache = createTranscriptCache(fetch, { threads: 0, bytes: 0 });
    cache.created('new');
    expect(cache.get('new')).toMatchObject({ items: [], loaded: true, loading: false });
    await cache.ensure('new');
    await cache.earlier('new');
    await cache.prefetch(['new']);
    cache.reread(['new']);
    cache.reset();
    // Rows the host sends for it still land, and a zero budget evicts nothing held.
    cache.applyRows(changes([item(2, { threadId: 'new' })]));
    await Promise.resolve();
    expect(fetch).not.toHaveBeenCalled();
    expect(cache.get('new').items.map((entry) => entry.seq)).toEqual([2]);
    // Confirmed, it runs the reread asked for meanwhile, like any other thread.
    cache.confirmed('new');
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledWith('new', undefined));
  });

  it('forgets a thread created here and never confirmed, and nothing else', async () => {
    const fetch = vi.fn(async (threadId: string) => page([item(1, { threadId })], null, threadId));
    const cache = createTranscriptCache(fetch);
    await cache.ensure('a');
    cache.created('new');
    const changed = vi.fn();
    cache.subscribe('new', changed);
    cache.forget('new');
    cache.forget('a');
    expect(changed).toHaveBeenCalledOnce();
    expect(cache.get('new')).toMatchObject({ items: [], loaded: false });
    expect(cache.get('a').loaded).toBe(true);
  });

  it('evicts idle threads least recently visited first once the budget is exceeded', async () => {
    const fetch = vi.fn(async (threadId: string) => page([item(1, { threadId })], null, threadId));
    const cache = createTranscriptCache(fetch, { threads: 2, bytes: 1 << 20 });
    for (const threadId of ['a', 'b', 'c']) {
      const stop = cache.subscribe(threadId, vi.fn());
      await cache.ensure(threadId);
      stop();
      await Promise.resolve();
    }
    expect(cache.get('a').loaded).toBe(false);
    expect(cache.get('b').loaded).toBe(true);
    expect(cache.get('c').loaded).toBe(true);
    // A subscribed thread is never evicted, however old, and does not
    // count against the idle budget.
    const keep = cache.subscribe('b', vi.fn());
    for (const threadId of ['d', 'e']) {
      const stop = cache.subscribe(threadId, vi.fn());
      await cache.ensure(threadId);
      stop();
      await Promise.resolve();
    }
    expect(cache.get('b').loaded).toBe(true);
    expect(cache.get('c').loaded).toBe(false);
    expect(cache.get('d').loaded).toBe(true);
    expect(cache.get('e').loaded).toBe(true);
    keep();
  });

  it('evicts by bytes as well as by count', async () => {
    const big = (threadId: string) =>
      page([item(1, { threadId, text: 'x'.repeat(600) })], null, threadId);
    const cache = createTranscriptCache(async (threadId) => big(threadId), {
      threads: 10,
      bytes: 1000,
    });
    for (const threadId of ['a', 'b']) {
      const stop = cache.subscribe(threadId, vi.fn());
      await cache.ensure(threadId);
      stop();
      await Promise.resolve();
    }
    expect(cache.get('a').loaded).toBe(false);
    expect(cache.get('b').loaded).toBe(true);
  });

  it('counts tool output, tool arguments, peer status, and attachments in byte eviction and tightens default budget', async () => {
    expect(DEFAULT_BUDGET).toEqual({ threads: 16, bytes: 32 * 1024 * 1024 });

    const heavyTool = item(1, {
      kind: 'tool',
      text: '',
      tool: {
        name: 'bash',
        arguments: { command: 'cat log.txt', nested: ['a'.repeat(300)] },
        output: 'o'.repeat(500),
      },
      peer: { kind: 'message', prStatus: 'p'.repeat(100) },
      attachments: [{ path: '/tmp/a.png', name: 'a.png', mediaType: 'image/png' }],
    });
    expect(itemSize(heavyTool)).toBeGreaterThanOrEqual(900);

    // Circular structures in arguments never throw or hang.
    const cyclic: Record<string, unknown> = { payload: 'x'.repeat(200) };
    cyclic.self = cyclic;
    const cyclicItem = item(2, {
      kind: 'tool',
      text: '',
      tool: { name: 'custom', arguments: cyclic },
    });
    expect(itemSize(cyclicItem)).toBeGreaterThanOrEqual(200);

    // Evicts idle threads whose footprint is entirely tool output + arguments (empty item.text).
    const cache = createTranscriptCache(
      async (threadId) =>
        page(
          [
            item(1, {
              threadId,
              kind: 'tool',
              text: '',
              tool: {
                name: 'bash',
                arguments: { command: 'x'.repeat(300) },
                output: 'y'.repeat(400),
              },
            }),
          ],
          null,
          threadId,
        ),
      { threads: 10, bytes: 1000 },
    );
    for (const threadId of ['a', 'b']) {
      const stop = cache.subscribe(threadId, vi.fn());
      await cache.ensure(threadId);
      stop();
      await Promise.resolve();
    }
    expect(cache.get('a').loaded).toBe(false);
    expect(cache.get('b').loaded).toBe(true);
  });

  it('prefetches cold threads a few at a time and skips warm ones', async () => {
    const pending = new Map<string, ReturnType<typeof deferred<TranscriptPage>>>();
    const fetch = vi.fn((threadId: string) => {
      const entry = deferred<TranscriptPage>();
      pending.set(threadId, entry);
      return entry.promise;
    });
    const cache = createTranscriptCache(fetch);
    const warm = cache.ensure('warm');
    await vi.waitFor(() => expect(pending.has('warm')).toBe(true));
    pending.get('warm')!.resolve(page([item(1, { threadId: 'warm' })], null, 'warm'));
    await warm;
    const done = cache.prefetch(['warm', 'a', 'b', 'c', 'd'], 2);
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(3));
    expect(fetch.mock.calls.map(([threadId]) => threadId)).toEqual(['warm', 'a', 'b']);
    pending.get('a')!.resolve(page([item(1, { threadId: 'a' })], null, 'a'));
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(4));
    pending.get('b')!.resolve(page([item(1, { threadId: 'b' })], null, 'b'));
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(5));
    await vi.waitFor(() => expect(pending.has('c')).toBe(true));
    pending.get('c')!.resolve(page([item(1, { threadId: 'c' })], null, 'c'));
    await vi.waitFor(() => expect(pending.has('d')).toBe(true));
    pending.get('d')!.reject(new Error('gone'));
    await done;
    expect(cache.get('a').loaded).toBe(true);
    expect(cache.get('d').loaded).toBe(false);
  });

  it('lays item rows that arrive during a page load over the page', async () => {
    const response = deferred<TranscriptPage>();
    const cache = createTranscriptCache(() => response.promise);
    const stop = cache.subscribe('a', vi.fn());
    void cache.ensure('a');
    cache.applyRows(changes([item(3, { text: 'new' })], [{ threadId: 'a', id: 'item-1' }]));
    response.resolve(page([item(1), item(2)]));
    await vi.waitFor(() => expect(cache.get('a').loaded).toBe(true));
    expect(cache.get('a').items.map((value) => [value.seq, value.text])).toEqual([
      [2, 'Message 2'],
      [3, 'new'],
    ]);
    stop();
  });

  it('takes a stored row over a resolved copy, and ignores live text after an item finished', async () => {
    const cache = createTranscriptCache(async () =>
      page([item(1, { kind: 'question', state: 'resolved' }), item(2, { state: 'running' })]),
    );
    const stop = cache.subscribe('a', vi.fn());
    await cache.ensure('a');
    cache.applyRows(
      changes([item(1, { kind: 'question', state: 'resolved', text: 'answered' }), item(2)]),
    );
    cache.applyLive('a', item(2, { state: 'running', text: 'late' }));
    expect(cache.get('a').items.map((value) => [value.state, value.text])).toEqual([
      ['resolved', 'answered'],
      ['complete', 'Message 2'],
    ]);
    cache.applyRows({ ...changes([]), deletedThreads: ['a'] });
    expect(cache.get('a').loaded).toBe(false);
    stop();
  });

  it('retains all loaded pages after every subscriber leaves', async () => {
    const fetch = vi
      .fn()
      .mockResolvedValueOnce(page([item(3)], 3))
      .mockResolvedValueOnce(page([item(1), item(2)]));
    const cache = createTranscriptCache(fetch);
    const first = cache.subscribe('a', vi.fn());
    const last = cache.subscribe('a', vi.fn());
    await cache.ensure('a');
    await cache.earlier('a');
    first();
    await Promise.resolve();
    expect(cache.get('a').items.map((value) => value.seq)).toEqual([1, 2, 3]);
    last();
    await Promise.resolve();
    expect(cache.get('a').items.map((value) => value.seq)).toEqual([1, 2, 3]);
  });

  it('preserves loaded history and in-flight requests across StrictMode resubscription', async () => {
    const response = deferred<TranscriptPage>();
    const fetch = vi.fn(() => response.promise);
    const cache = createTranscriptCache(fetch);
    const first = cache.subscribe('a', vi.fn());
    const request = cache.ensure('a');
    first();
    const second = cache.subscribe('a', vi.fn());
    await Promise.resolve();
    expect(cache.ensure('a')).toBe(request);
    response.resolve(page([item(1)]));
    await request;
    const loaded = cache.get('a');
    second();
    const third = cache.subscribe('a', vi.fn());
    await Promise.resolve();
    await cache.ensure('a');
    expect(cache.get('a')).toBe(loaded);
    expect(fetch).toHaveBeenCalledOnce();
    third();
    await Promise.resolve();
    expect(cache.get('a').items.map((value) => value.seq)).toEqual([1]);
  });

  it.each(['resolve', 'reject'] as const)(
    'lets an earlier page in flight when the subscriber leaves %s for the next subscriber',
    async (settle) => {
      const response = deferred<TranscriptPage>();
      const fetch = vi
        .fn()
        .mockResolvedValueOnce(page([item(3)], 3))
        .mockReturnValueOnce(response.promise);
      const cache = createTranscriptCache(fetch);
      const stop = cache.subscribe('a', vi.fn());
      await cache.ensure('a');
      const beforeCommit = vi.fn();
      const old = cache.earlier('a', beforeCommit);
      await Promise.resolve();
      stop();
      await Promise.resolve();
      const changed = vi.fn();
      const stopNew = cache.subscribe('a', changed);
      // The warm page renders at once; the page still in flight is the
      // same thread in the same session, so it is awaited, not discarded.
      expect(cache.get('a').items.map((value) => value.seq)).toEqual([3]);
      expect(cache.ensure('a')).toBe(old);
      if (settle === 'resolve') response.resolve(page([item(1), item(2)]));
      else response.reject(new Error('Old request failed'));
      await old;
      if (settle === 'resolve') {
        expect(cache.get('a').items.map((value) => value.seq)).toEqual([1, 2, 3]);
        expect(beforeCommit).toHaveBeenCalledOnce();
      } else {
        expect(cache.get('a').items.map((value) => value.seq)).toEqual([3]);
        expect(cache.get('a').error).toMatch(/Old request failed/);
      }
      expect(fetch).toHaveBeenCalledTimes(2);
      stopNew();
    },
  );

  it('keeps pending questions, approvals and alerts outside the latest page cutoff', async () => {
    const controls = [
      item(1, { kind: 'question', state: 'pending' }),
      item(2, { kind: 'approval', state: 'pending' }),
      item(3, { kind: 'system' }),
    ];
    const cache = createTranscriptCache(async () => page([item(101)], 101));
    await cache.ensure('a', controls);
    expect(cache.get('a').items.map((value) => value.seq)).toEqual([1, 2, 3, 101]);
    cache.apply({ kind: 'item', threadId: 'a', item: { ...controls[0], state: 'resolved' } });
    cache.apply({ kind: 'status', threadId: 'a', status: 'idle' });
    expect(cache.get('a').items.map((value) => value.state)).toEqual([
      'resolved',
      'resolved',
      'complete',
      'complete',
    ]);
  });

  it('seeds active calls older than the latest page and keeps completed results only in loaded transcripts', async () => {
    const active = [
      item(1, { kind: 'tool', state: 'pending' }),
      item(2, { kind: 'tool', state: 'running' }),
    ];
    let metadata: Snapshot = {
      alerts: {},
      activity: {},
      queued: [],
      threads: [],
      items: active,
    };
    const response = deferred<TranscriptPage>();
    const fetch = vi.fn(() => response.promise);
    const cache = createTranscriptCache(fetch);
    const loading = cache.ensure('a', metadata.items);
    expect(cache.get('a').items).toEqual(active);
    const completed = {
      kind: 'item' as const,
      threadId: 'a',
      item: { ...active[1], state: 'complete' as const, text: 'Build succeeded' },
    };
    metadata = applyMetadataEvent(metadata, completed);
    cache.apply(completed);
    response.resolve(
      page(
        Array.from({ length: 100 }, (_, index) => item(index + 101)),
        101,
      ),
    );
    await loading;
    expect(metadata.items).toEqual([active[0]]);
    expect(cache.get('a').items).toHaveLength(102);
    expect(cache.get('a').items[0]).toMatchObject(active[0]);
    expect(cache.get('a').items[1]).toMatchObject(completed.item);
    expect(cache.get('a').before).toBe(101);
    expect(fetch).toHaveBeenCalledExactlyOnceWith('a', undefined);
    const background = {
      kind: 'item' as const,
      threadId: 'background',
      item: { ...active[1], threadId: 'background' },
    };
    metadata = applyMetadataEvent(metadata, background);
    cache.apply(background);
    const backgroundCompleted = {
      ...background,
      item: { ...background.item, state: 'complete' as const, text: 'Background result' },
    };
    metadata = applyMetadataEvent(metadata, backgroundCompleted);
    cache.apply(backgroundCompleted);
    expect(metadata.items).toEqual([active[0]]);
    expect(cache.get('background').items).toEqual([]);
    expect(fetch).toHaveBeenCalledTimes(1);
  });

  it('does not resurrect retry-discarded items from a page already in flight', async () => {
    const response = deferred<TranscriptPage>();
    const cache = createTranscriptCache(() => response.promise);
    const request = cache.ensure('a');
    cache.apply({ kind: 'retry', threadId: 'a', discarded: ['item-2'] });
    response.resolve(page([item(1), item(2, { state: 'running' }), item(3)]));
    await request;
    expect(cache.get('a').items.map((value) => value.seq)).toEqual([1, 3]);
  });

  it('settles approvals and running text when terminal status arrives before the page', async () => {
    const response = deferred<TranscriptPage>();
    const cache = createTranscriptCache(() => response.promise);
    const request = cache.ensure('a');
    cache.apply({ kind: 'status', threadId: 'a', status: 'disconnected' });
    response.resolve(
      page([
        item(1, { kind: 'approval', state: 'pending' }),
        item(2, { kind: 'assistant', state: 'running' }),
        item(3, { kind: 'reasoning', state: 'running' }),
      ]),
    );
    await request;
    expect(cache.get('a').items.map((value) => value.state)).toEqual([
      'resolved',
      'complete',
      'complete',
    ]);
  });

  it('applies the items a stop settled as the owner stored them, deriving nothing', async () => {
    const cache = createTranscriptCache(async () =>
      page([
        item(1, { kind: 'approval', state: 'pending' }),
        item(2, { kind: 'assistant', state: 'running' }),
      ]),
    );
    await cache.ensure('a');
    cache.apply({
      kind: 'status',
      threadId: 'a',
      status: 'disconnected',
      items: [item(2, { kind: 'assistant', state: 'complete', text: 'stored' })],
    });
    expect(cache.get('a').items.map((value) => [value.state, value.text])).toEqual([
      ['pending', 'Message 1'],
      ['complete', 'stored'],
    ]);
  });

  it('ignores late pages after thread deletion, even when another request uses the same ID', async () => {
    const response = deferred<TranscriptPage>();
    const fetch = vi
      .fn()
      .mockReturnValueOnce(response.promise)
      .mockResolvedValueOnce(page([item(2)]));
    const cache = createTranscriptCache(fetch);
    const deleted = cache.ensure('a');
    await Promise.resolve();
    cache.apply({ kind: 'threadDeleted', threadId: 'a' });
    await cache.ensure('a');
    response.resolve(page([item(1)]));
    await deleted;
    expect(cache.get('a').items.map((value) => value.seq)).toEqual([2]);
  });

  it('keeps loaded history and its cursor after failure, and permits explicit retry', async () => {
    const fetch = vi
      .fn()
      .mockResolvedValueOnce(page([item(2)], 2))
      .mockRejectedValueOnce(new Error('Database unavailable'))
      .mockResolvedValueOnce(page([item(1)]));
    const cache = createTranscriptCache(fetch);
    await cache.ensure('a');
    await cache.earlier('a');
    expect(cache.get('a')).toMatchObject({ loaded: true, loading: false, before: 2 });
    expect(cache.get('a').error).toContain('Database unavailable');
    expect(cache.get('a').items).toHaveLength(1);
    await cache.earlier('a');
    expect(cache.get('a').error).toBeUndefined();
    expect(cache.get('a').items.map((value) => value.seq)).toEqual([1, 2]);
  });

  it('a reread replaces what its page covers, dropping rows deleted before the cursor', async () => {
    const fetch = vi
      .fn()
      .mockResolvedValueOnce(page([item(1), item(2), item(3)]))
      .mockResolvedValueOnce(page([item(2, { text: 'edited' })]))
      .mockResolvedValueOnce(page([item(5), item(6)], 5))
      .mockResolvedValueOnce(page([]));
    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('a', vi.fn());
    await cache.ensure('a');
    cache.reread();
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    await vi.waitFor(() =>
      expect(cache.get('a').items.map((value) => [value.seq, value.text])).toEqual([[2, 'edited']]),
    );
    cache.applyRows(changes([item(1), item(3), item(5)]));
    cache.reread();
    await vi.waitFor(() =>
      expect(cache.get('a').items.map((value) => value.seq)).toEqual([1, 2, 3, 5, 6]),
    );
    cache.reread();
    await vi.waitFor(() => expect(cache.get('a').items).toEqual([]));
    stop();
  });

  it('a reread never takes an item it holds as finished back to running', async () => {
    const running = [
      item(1, { state: 'running', text: 'half' }),
      item(2, { kind: 'approval', state: 'pending' }),
    ];
    const fetch = vi.fn().mockResolvedValueOnce(page(running)).mockResolvedValueOnce(page(running));
    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('a', vi.fn());
    await cache.ensure('a');
    cache.apply({ kind: 'status', threadId: 'a', status: 'disconnected' });
    cache.reread();
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    await vi.waitFor(() => expect(cache.get('a').loading).toBe(false));
    expect(cache.get('a').items.map((value) => [value.id, value.state])).toEqual([
      ['item-1', 'complete'],
      ['item-2', 'resolved'],
    ]);
    stop();
  });

  it('retries a failed reread as a latest-page read, never as older history', async () => {
    const fetch = vi
      .fn()
      .mockResolvedValueOnce(page([item(2)], 2))
      .mockRejectedValueOnce(new Error('Link down'))
      .mockResolvedValueOnce(page([item(3)], 3));
    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('a', vi.fn());
    await cache.ensure('a');
    cache.reread();
    await vi.waitFor(() => expect(cache.get('a').error).toContain('Link down'));
    await cache.earlier('a');
    expect(fetch).toHaveBeenLastCalledWith('a', undefined);
    expect(cache.get('a').error).toBeUndefined();
    expect(cache.get('a').items.map((value) => value.seq)).toEqual([2, 3]);
    stop();
  });

  it('reread refreshes only subscribed threads immediately and refreshes idle warm entries lazily on visit', async () => {
    const pending = new Map<string, ReturnType<typeof deferred<TranscriptPage>>>();
    const fetch = vi.fn((threadId: string) => {
      const next = deferred<TranscriptPage>();
      pending.set(threadId, next);
      return next.promise;
    });
    const cache = createTranscriptCache(fetch, { threads: 20, bytes: 1 << 20 });
    const ids = Array.from({ length: 20 }, (_, i) => `t-${i}`);
    for (const threadId of ids) {
      const loading = cache.ensure(threadId);
      pending
        .get(threadId)!
        .resolve(page([item(1, { threadId, text: `initial-${threadId}` })], null, threadId));
      await loading;
    }
    fetch.mockClear();
    pending.clear();

    const stopVisible = cache.subscribe('t-0', vi.fn());
    cache.reread();

    expect(fetch).toHaveBeenCalledTimes(1);
    expect(fetch).toHaveBeenCalledWith('t-0', undefined);
    for (const threadId of ids.slice(1)) {
      expect(cache.get(threadId)).toMatchObject({
        loaded: true,
        loading: false,
        items: [expect.objectContaining({ text: `initial-${threadId}` })],
      });
    }

    pending
      .get('t-0')!
      .resolve(page([item(2, { threadId: 't-0', text: 'fresh-t-0' })], null, 't-0'));
    await vi.waitFor(() => expect(cache.get('t-0').items[0]?.text).toBe('fresh-t-0'));

    // Switching back to a warm idle thread renders cached items immediately without loading state,
    // and refreshes in the background.
    const stopIdle = cache.subscribe('t-5', vi.fn());
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(fetch).toHaveBeenLastCalledWith('t-5', undefined);
    expect(cache.get('t-5')).toMatchObject({
      loaded: true,
      loading: false,
      items: [expect.objectContaining({ text: 'initial-t-5' })],
    });
    // A subsequent ensure while the background refresh is in flight deduplicates it.
    const inflight = cache.ensure('t-5');
    expect(fetch).toHaveBeenCalledTimes(2);
    pending
      .get('t-5')!
      .resolve(page([item(2, { threadId: 't-5', text: 'fresh-t-5' })], null, 't-5'));
    await inflight;
    expect(cache.get('t-5').items[0]?.text).toBe('fresh-t-5');

    // Ensuring another idle warm thread directly without subscribe also refreshes in the background.
    const ensured = cache.ensure('t-9');
    expect(fetch).toHaveBeenCalledTimes(3);
    expect(fetch).toHaveBeenLastCalledWith('t-9', undefined);
    expect(cache.get('t-9')).toMatchObject({ loaded: true, loading: false });
    pending
      .get('t-9')!
      .resolve(page([item(2, { threadId: 't-9', text: 'fresh-t-9' })], null, 't-9'));
    await ensured;
    expect(cache.get('t-9').items[0]?.text).toBe('fresh-t-9');

    stopVisible();
    stopIdle();
  });

  it('deferred refresh rebuilds invalidated pages so missed disconnect messages are recoverable when post-reconnect activity exceeds one page', async () => {
    const firstPage = Array.from({ length: 100 }, (_, i) =>
      item(i + 1, { threadId: 'peer', text: `msg-${i + 1}` }),
    );
    const pendingQuestion = item(50, {
      id: 'open-q',
      threadId: 'peer',
      kind: 'question',
      state: 'pending',
    });
    const missed = item(101, { threadId: 'peer', text: 'missed-101' });
    const postReconnect = Array.from({ length: 100 }, (_, i) =>
      item(i + 102, { threadId: 'peer', text: `msg-${i + 102}` }),
    );
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page([...firstPage, pendingQuestion], null, 'peer'))
      .mockResolvedValueOnce(page(postReconnect, 102, 'peer'))
      .mockResolvedValueOnce(page([...firstPage, missed], null, 'peer'));

    const cache = createTranscriptCache(fetch);
    await cache.ensure('peer');
    expect(cache.get('peer').items).toHaveLength(101);

    // Disconnect + reconnect while unsubscribed: item 101 was missed, reread defers.
    cache.reread(['peer']);
    expect(fetch).toHaveBeenCalledTimes(1);

    // Over one page (100 items: 102..201) arrives while still unsubscribed.
    for (const next of postReconnect) {
      cache.apply({ kind: 'item', threadId: 'peer', item: next });
    }

    // Reopening rebuilds from the latest page (102..201, before: 102) without gluing stale 1..100
    // across the missed gap, while keeping the unsettled off-page control.
    const stop = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(cache.get('peer').before).toBe(102);
    const afterRebuild = cache.get('peer').items.map((entry) => entry.seq);
    expect(afterRebuild).toEqual([50, ...postReconnect.map((entry) => entry.seq)]);
    expect(cache.get('peer').items.find((entry) => entry.id === 'open-q')).toBeDefined();

    // Scrolling back loads before: 102 and recovers the missed message 101 with no gap.
    await cache.earlier('peer');
    expect(fetch).toHaveBeenLastCalledWith('peer', 102);
    const allSeqs = cache
      .get('peer')
      .items.filter((entry) => entry.id !== 'open-q')
      .map((entry) => entry.seq);
    expect(allSeqs).toEqual(Array.from({ length: 201 }, (_, i) => i + 1));
    expect(cache.get('peer').items.find((entry) => entry.seq === 101)?.text).toBe('missed-101');
    stop();
  });

  it('preserves rebuild across a failed deferred refresh and subsequent reconnect retry', async () => {
    const firstPage = Array.from({ length: 100 }, (_, i) =>
      item(i + 1, { threadId: 'peer', text: `msg-${i + 1}` }),
    );
    const missed = item(101, { threadId: 'peer', text: 'missed-101' });
    const postReconnect = Array.from({ length: 100 }, (_, i) =>
      item(i + 102, { threadId: 'peer', text: `msg-${i + 102}` }),
    );
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page(firstPage, null, 'peer'))
      .mockRejectedValueOnce(new Error('Link dropped again'))
      .mockResolvedValueOnce(page(postReconnect, 102, 'peer'))
      .mockResolvedValueOnce(page([...firstPage, missed], null, 'peer'));

    const cache = createTranscriptCache(fetch);
    await cache.ensure('peer');
    cache.reread(['peer']);
    for (const next of postReconnect) {
      cache.apply({ kind: 'item', threadId: 'peer', item: next });
    }

    // Reopen triggers a deferred rebuild that fails.
    const stop = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    expect(cache.get('peer').error).toContain('Link dropped again');

    // A subsequent reconnect reread while subscribed must still rebuild (not downgrade to 'latest').
    cache.reread(['peer']);
    await cache.ensure('peer');
    expect(fetch).toHaveBeenCalledTimes(3);
    expect(cache.get('peer').error).toBeUndefined();
    expect(cache.get('peer').before).toBe(102);
    expect(cache.get('peer').items.map((entry) => entry.seq)).toEqual(
      postReconnect.map((entry) => entry.seq),
    );

    await cache.earlier('peer');
    expect(cache.get('peer').items.find((entry) => entry.seq === 101)?.text).toBe('missed-101');
    stop();
  });

  it('drops off-page tools that completed during disconnection on deferred rebuild, while keeping tools still active in initial', async () => {
    const finishedTool = item(100, {
      id: 'tool-done',
      threadId: 'peer',
      kind: 'tool',
      state: 'running',
      text: 'running...',
    });
    const stillRunningTool = item(99, {
      id: 'tool-live',
      threadId: 'peer',
      kind: 'tool',
      state: 'running',
      text: 'still running',
    });
    const completedTool = { ...finishedTool, state: 'complete' as const, text: 'final output' };
    const postReconnect = Array.from({ length: 100 }, (_, i) =>
      item(i + 101, { threadId: 'peer', text: `msg-${i + 101}` }),
    );
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page([stillRunningTool, finishedTool], null, 'peer'))
      .mockResolvedValueOnce(page(postReconnect, 101, 'peer'))
      .mockResolvedValueOnce(page([stillRunningTool, completedTool], null, 'peer'));

    const cache = createTranscriptCache(fetch);
    await cache.ensure('peer', [stillRunningTool, finishedTool]);

    // Disconnect + reconnect while idle: tool-done completes while disconnected, then 100 newer
    // messages arrive before revisit. Reopen happens BEFORE the delayed snapshot arrives.
    cache.reread(['peer']);
    for (const next of postReconnect) {
      cache.apply({ kind: 'item', threadId: 'peer', item: next });
    }

    const rebuildPage = deferred<TranscriptPage>();
    fetch.mockReset();
    fetch
      .mockReturnValueOnce(rebuildPage.promise)
      .mockResolvedValueOnce(page([stillRunningTool, completedTool], null, 'peer'));

    // Revisit starts the rebuild with stale pre-snapshot `initial` containing both tools.
    const stop = cache.subscribe('peer', vi.fn());
    const rebuilding = cache.ensure('peer', [stillRunningTool, finishedTool]);

    // Delayed fresh snapshot arrives while the rebuild is in flight: only tool-live is still active.
    cache.reconcileControls(['peer'], [stillRunningTool]);
    rebuildPage.resolve(page(postReconnect, 101, 'peer'));
    await rebuilding;

    expect(cache.get('peer').items.find((entry) => entry.id === 'tool-done')).toBeUndefined();
    expect(cache.get('peer').items.find((entry) => entry.id === 'tool-live')?.state).toBe(
      'running',
    );

    // Scrolling back loads the completed tool with its final output.
    await cache.earlier('peer');
    expect(cache.get('peer').items.find((entry) => entry.id === 'tool-done')).toMatchObject({
      state: 'complete',
      text: 'final output',
    });
    stop();
  });

  it('preserves off-page running tools across failed and queued rebuild retries with empty initial', async () => {
    const runningTool = item(1, {
      id: 'tool-live',
      threadId: 'peer',
      kind: 'tool',
      state: 'running',
      text: 'long running',
    });
    const postReconnect = Array.from({ length: 100 }, (_, i) =>
      item(i + 101, { threadId: 'peer', text: `msg-${i + 101}` }),
    );
    const inFlight = deferred<TranscriptPage>();
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page([runningTool, item(50, { threadId: 'peer' })], null, 'peer'))
      .mockRejectedValueOnce(new Error('Link down'))
      .mockReturnValueOnce(inFlight.promise)
      .mockResolvedValueOnce(page(postReconnect, 101, 'peer'));

    const cache = createTranscriptCache(fetch);
    await cache.ensure('peer', [runningTool]);

    // Deferred rebuild fails on revisit.
    cache.reread(['peer']);
    const stop = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    expect(cache.get('peer').error).toContain('Link down');

    // Reconnect retry (with empty initial) starts a rebuild; another reread queues a follow-up rebuild.
    cache.reread(['peer']);
    cache.reread(['peer']);
    inFlight.resolve(page(postReconnect, 101, 'peer'));
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(4));
    await vi.waitFor(() => expect(cache.get('peer').before).toBe(101));
    expect(cache.get('peer').items.find((entry) => entry.id === 'tool-live')).toMatchObject({
      state: 'running',
    });
    stop();
  });

  it('skips startup prefetch when clientOnly, disconnected, or RTT exceeds 20 ms', () => {
    expect(shouldStartupPrefetch({ state: 'local' })).toBe(true);
    expect(shouldStartupPrefetch({ state: 'local', clientOnly: true })).toBe(false);
    expect(shouldStartupPrefetch({ state: 'connecting', host: 'box', attempts: 1 })).toBe(false);
    expect(
      shouldStartupPrefetch({
        state: 'reconnecting',
        host: 'box',
        since: '2026-12-03T00:00:00Z',
        attempts: 1,
        error: 'dropped',
      }),
    ).toBe(false);
    expect(
      shouldStartupPrefetch({ state: 'connected', host: 'lan', rttMs: 8, samples: [5, 8, 12] }),
    ).toBe(true);
    expect(
      shouldStartupPrefetch({ state: 'connected', host: 'wan', rttMs: 25, samples: [10, 15] }),
    ).toBe(false);
    expect(
      shouldStartupPrefetch({ state: 'connected', host: 'wan', rttMs: 12, samples: [8, 21] }),
    ).toBe(false);
    expect(
      shouldStartupPrefetch({ state: 'connected', host: 'lan', clientOnly: true, rttMs: 2 }),
    ).toBe(false);
  });

  it('never brings back an item whose tombstone arrived before a late live frame', async () => {
    const cache = createTranscriptCache(async () => page([item(1)]));
    const stop = cache.subscribe('a', vi.fn());
    await cache.ensure('a');
    const running = item(2, { state: 'running', text: 'partial' });
    cache.applyLive('a', running);
    cache.applyRows(changes([], [{ threadId: 'a', id: running.id }]));
    cache.applyLive('a', { ...running, text: 'partial and more' });
    expect(cache.get('a').items.map((value) => value.id)).toEqual(['item-1']);
    stop();
  });

  /** The texts and tool commands the cache publishes for `item-2`, in order. */
  async function watch() {
    const cache = createTranscriptCache(async () => page([item(1)]));
    const shown: string[] = [];
    const stop = cache.subscribe('a', () => {
      const running = cache.get('a').items.find((value) => value.id === 'item-2');
      if (running) shown.push(running.tool ? JSON.stringify(running.tool.arguments) : running.text);
    });
    await cache.ensure('a');
    return { cache, shown, stop };
  }
  const grows = (shown: string[]) =>
    shown.every((text, index) => index === 0 || text.length >= shown[index - 1].length);

  it('never shows a running item older when its stored row trails the live lane', async () => {
    const { cache, shown, stop } = await watch();
    const running = item(2, { state: 'running', text: 'The build', rev: 4 });
    cache.applyLive('a', running);
    cache.applyLive('a', { ...running, text: 'The build passed', rev: 6 });
    cache.applyRows(changes([running]));
    cache.applyLive('a', { ...running, text: 'The build passed on main', rev: 8 });
    cache.applyRows(
      changes([{ ...running, state: 'complete', text: 'The build passed on main.', rev: 9 }]),
    );
    expect(grows(shown)).toBe(true);
    expect(cache.get('a').items.at(-1)).toMatchObject({
      state: 'complete',
      text: 'The build passed on main.',
    });
    stop();
  });

  it('never shows a running item older when a live frame replays after its row', async () => {
    const { cache, shown, stop } = await watch();
    const running = item(2, { state: 'running', text: 'The build passed on', rev: 7 });
    cache.applyRows(changes([running]));
    cache.applyLive('a', { ...running, text: 'The build passed', rev: 6 });
    cache.applyLive('a', { ...running, text: 'The build passed on main', rev: 8 });
    expect(grows(shown)).toBe(true);
    expect(cache.get('a').items.at(-1)?.text).toBe('The build passed on main');
    stop();
  });

  it('never shows a running tool call with older arguments from a trailing row', async () => {
    const { cache, shown, stop } = await watch();
    const tool = (command: string, rev: number) =>
      item(2, {
        kind: 'tool',
        state: 'running',
        text: '',
        tool: { name: 'bash', arguments: JSON.stringify({ command }) },
        rev,
      });
    cache.applyLive('a', tool('make', 2));
    cache.applyLive('a', tool('make test', 5));
    cache.applyRows(changes([tool('make', 3)]));
    expect(grows(shown)).toBe(true);
    expect(cache.get('a').items.at(-1)?.tool?.arguments).toBe(
      JSON.stringify({ command: 'make test' }),
    );
    stop();
  });

  it('finishes a running item with a lower or equal rev on every path', async () => {
    const done = (rev: number) =>
      item(2, { state: 'complete', text: 'The build passed on main.', rev });
    const running = item(2, { state: 'running', text: 'The build passed', rev: 9 });

    const rows = await watch();
    rows.cache.applyLive('a', running);
    rows.cache.applyRows(changes([done(5)]));
    expect(rows.cache.get('a').items.at(-1)?.state).toBe('complete');
    rows.stop();

    const live = await watch();
    live.cache.applyRows(changes([running]));
    live.cache.applyLive('a', done(9));
    expect(live.cache.get('a').items.at(-1)?.state).toBe('complete');
    live.stop();

    const reread = createTranscriptCache(
      vi
        .fn()
        .mockResolvedValueOnce(page([item(1)]))
        .mockResolvedValueOnce(page([item(1), done(3)])),
    );
    const stop = reread.subscribe('a', vi.fn());
    await reread.ensure('a');
    reread.applyLive('a', running);
    reread.reread(['a']);
    await vi.waitFor(() => expect(reread.get('a').items.at(-1)?.state).toBe('complete'));
    stop();
  });

  it('tracks page.stale and rebuilds contiguously across multi-page catch-up when stale clears', async () => {
    const cached = Array.from({ length: 100 }, (_, i) =>
      item(i + 1, { threadId: 'peer', text: `cached-${i + 1}` }),
    );
    const newest = Array.from({ length: 100 }, (_, i) =>
      item(i + 202, { threadId: 'peer', text: `fresh-${i + 202}` }),
    );
    const middle = Array.from({ length: 100 }, (_, i) =>
      item(i + 102, { threadId: 'peer', text: `middle-${i + 102}` }),
    );
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce({
        ...page(cached, null, 'peer'),
        stale: { host: 'devbox', state: 'fetching' },
      })
      .mockResolvedValueOnce(page(newest, 202, 'peer'))
      .mockResolvedValueOnce(page([item(101, { threadId: 'peer' }), ...middle], 101, 'peer'));

    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    expect(cache.get('peer').stale).toEqual({ host: 'devbox', state: 'fetching' });

    cache.reread(['peer']);
    await vi.waitFor(() => expect(cache.get('peer').stale).toBeUndefined());
    expect(cache.get('peer').before).toBe(202);
    expect(cache.get('peer').items.map((entry) => entry.seq)).toEqual(
      newest.map((entry) => entry.seq),
    );

    await cache.earlier('peer');
    expect(fetch).toHaveBeenLastCalledWith('peer', 202);
    expect(cache.get('peer').items[0]?.seq).toBe(101);
    stop();
  });

  it('upgrades a queued reread to rebuild when completion notification precedes the in-flight stale response', async () => {
    const cached = Array.from({ length: 100 }, (_, i) =>
      item(i + 1, { threadId: 'peer', text: `cached-${i + 1}` }),
    );
    const newest = Array.from({ length: 100 }, (_, i) =>
      item(i + 202, { threadId: 'peer', text: `fresh-${i + 202}` }),
    );
    const first = deferred<TranscriptPage>();
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockReturnValueOnce(first.promise)
      .mockResolvedValueOnce(page(newest, 202, 'peer'));

    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('peer', vi.fn());
    const loading = cache.ensure('peer');
    cache.reread(['peer']);
    first.resolve({
      ...page(cached, null, 'peer'),
      stale: { host: 'devbox', state: 'fetching' },
    });
    await loading;
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    await vi.waitFor(() => expect(cache.get('peer').stale).toBeUndefined());
    expect(cache.get('peer').before).toBe(202);
    expect(cache.get('peer').items.map((entry) => entry.seq)).toEqual(
      newest.map((entry) => entry.seq),
    );
    stop();
  });

  it('reread with rebuild=true rebuilds contiguously even without a prior page.stale marker, while offline stale keeps scrollback', async () => {
    const cached = Array.from({ length: 100 }, (_, i) =>
      item(i + 1, { threadId: 'peer', text: `cached-${i + 1}` }),
    );
    const newest = Array.from({ length: 100 }, (_, i) =>
      item(i + 202, { threadId: 'peer', text: `fresh-${i + 202}` }),
    );
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page(cached, null, 'peer'))
      .mockResolvedValueOnce(page(newest, 202, 'peer'))
      .mockResolvedValueOnce({
        ...page(newest, 202, 'peer'),
        stale: { host: 'devbox', state: 'offline' },
      })
      .mockResolvedValueOnce(page([item(302, { threadId: 'peer' })], 302, 'peer'));

    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    expect(cache.get('peer').stale).toBeUndefined();

    cache.reread(['peer'], true);
    await vi.waitFor(() => expect(cache.get('peer').before).toBe(202));
    expect(cache.get('peer').items.map((entry) => entry.seq)).toEqual(
      newest.map((entry) => entry.seq),
    );

    cache.reread(['peer']);
    await vi.waitFor(() => expect(cache.get('peer').stale?.state).toBe('offline'));
    cache.reread(['peer']);
    await vi.waitFor(() => expect(cache.get('peer').stale).toBeUndefined());
    expect(cache.get('peer').items[0]?.seq).toBe(202);
    expect(cache.get('peer').items.at(-1)?.seq).toBe(302);
    stop();
  });

  it('takes the copy that arrived last from a daemon that sends no rev', async () => {
    const { cache, stop } = await watch();
    const running = item(2, { state: 'running', text: 'The build passed' });
    cache.applyLive('a', running);
    cache.applyRows(changes([{ ...running, text: 'The build' }]));
    expect(cache.get('a').items.at(-1)?.text).toBe('The build');
    stop();
  });

  it.each<{ sent: string; items: Item[] }>([
    { sent: 'without its items', items: [] },
    { sent: 'with its items, as an older host sends', items: [item(1), item(2)] },
  ])('rereads a fork opened mid-copy once its history has copied, $sent', async ({ items }) => {
    const fetchPage = vi
      .fn()
      .mockResolvedValueOnce(page([]))
      .mockResolvedValueOnce(page([item(1), item(2)]));
    const cache = createTranscriptCache(fetchPage);
    await cache.ensure('a');
    expect(cache.get('a').items).toHaveLength(0);
    cache.apply({
      kind: 'thread',
      threadId: 'a',
      thread: { id: 'a', forkedFrom: { threadId: 'source', eventSeq: 9 } } as Thread,
      items,
    });
    await vi.waitFor(() =>
      expect(cache.get('a').items.map((value) => value.id)).toEqual(['item-1', 'item-2']),
    );
    expect(fetchPage).toHaveBeenCalledTimes(2);
  });

  it('does not eagerly install a whole transcript from a fork event', async () => {
    const cache = createTranscriptCache(async () => page([item(500)], 500));
    await cache.ensure('a');
    cache.apply({
      kind: 'thread',
      threadId: 'a',
      items: Array.from({ length: 500 }, (_, i) => item(i + 1)),
    });
    expect(cache.get('a').items).toHaveLength(1);
  });

  it('keeps every page of a thread the user leaves, so a return renders it with no read', async () => {
    const fetch = vi.fn(async (_threadId: string, before?: number) => {
      const top = before ?? 501;
      const from = Math.max(1, top - 100);
      return page(
        Array.from({ length: top - from }, (_, i) => item(from + i)),
        from > 1 ? from : null,
      );
    });
    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('a', vi.fn());
    await cache.ensure('a');
    await cache.earlier('a');
    await cache.earlier('a');
    for (let seq = 501; seq <= 620; seq++) cache.applyRows(changes([item(seq)]));
    const held = cache.get('a');
    expect(held.items).toHaveLength(420);
    expect(held.before).toBe(201);

    stop();
    await Promise.resolve();
    await Promise.resolve();
    expect(cache.get('a')).toBe(held);

    const back = cache.subscribe('a', vi.fn());
    await cache.ensure('a');
    expect(fetch).toHaveBeenCalledTimes(3);
    expect(cache.get('a')).toBe(held);
    back();
  });

  it('continues the loaded range when a warm peer thread refreshes on return', async () => {
    const fetch = vi.fn(async (threadId: string, before?: number) => {
      if (before === 201)
        return page(
          Array.from({ length: 100 }, (_, i) => item(101 + i, { threadId })),
          101,
          threadId,
        );
      const fresh = fetch.mock.calls.filter(([, cursor]) => cursor === undefined).length > 1;
      const from = fresh ? 211 : 201;
      return page(
        Array.from({ length: 100 }, (_, i) =>
          item(from + i, { threadId, text: fresh ? `fresh ${from + i}` : `Message ${from + i}` }),
        ),
        from,
        threadId,
      );
    });
    const cache = createTranscriptCache(fetch, undefined, (id) => id === 'peer');
    const leave = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    await cache.earlier('peer');
    expect(cache.get('peer').items).toHaveLength(200);
    leave();
    await Promise.resolve();

    const back = cache.subscribe('peer', vi.fn());
    await vi.waitFor(() => expect(cache.get('peer').items.at(-1)?.seq).toBe(310));
    const state = cache.get('peer');
    expect(state.before).toBe(101);
    expect(state.items.map((entry) => entry.seq)).toEqual(
      Array.from({ length: 210 }, (_, i) => 101 + i),
    );
    expect(state.items.find((entry) => entry.seq === 250)?.text).toBe('fresh 250');
    expect(state.items.find((entry) => entry.seq === 150)?.text).toBe('Message 150');
    back();
  });

  /** The loaded seqs from the cursor up hold no gap, so `earlier()` can reach every missing item. */
  function contiguous(cache: ReturnType<typeof createTranscriptCache>, threadId: string) {
    const { items, before } = cache.get(threadId);
    const seqs = items.map((entry) => entry.seq!).filter((seq) => before === null || seq >= before);
    return seqs.every((seq, i) => i === 0 || seq === seqs[i - 1] + 1);
  }

  const peerPages = (pages: Record<string, [number, number, number | null]>) =>
    vi.fn(async (threadId: string, before?: number) => {
      const key = String(before ?? 'latest');
      const queue = pages[key];
      const [from, to, cursor] = queue;
      return page(
        Array.from({ length: to - from + 1 }, (_, i) => item(from + i, { threadId })),
        cursor,
        threadId,
      );
    });

  it('rebuilds a returning peer thread whose latest page starts past the end of its last read', async () => {
    const latest = deferred<TranscriptPage>();
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(
        page(
          Array.from({ length: 100 }, (_, i) => item(i + 1, { threadId: 'peer' })),
          null,
          'peer',
        ),
      )
      .mockReturnValueOnce(latest.promise);
    const cache = createTranscriptCache(fetch, undefined, (id) => id === 'peer');
    const leave = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    leave();
    await Promise.resolve();
    cache.applyLive('peer', item(150, { threadId: 'peer' }));

    const back = cache.subscribe('peer', vi.fn());
    cache.applyLive('peer', item(301, { threadId: 'peer' }));
    latest.resolve(
      page(
        Array.from({ length: 100 }, (_, i) => item(i + 202, { threadId: 'peer' })),
        202,
        'peer',
      ),
    );
    await vi.waitFor(() => expect(cache.get('peer').before).toBe(202));
    expect(contiguous(cache, 'peer')).toBe(true);
    back();
  });

  it('keeps a peer range through the reread that confirms a selection', async () => {
    const fetch = peerPages({
      latest: [211, 310, 211],
      '211': [111, 210, 111],
    });
    fetch
      .mockResolvedValueOnce(
        page(
          Array.from({ length: 100 }, (_, i) => item(201 + i, { threadId: 'peer' })),
          201,
          'peer',
        ),
      )
      .mockResolvedValueOnce(
        page(
          Array.from({ length: 100 }, (_, i) => item(101 + i, { threadId: 'peer' })),
          101,
          'peer',
        ),
      );
    const cache = createTranscriptCache(fetch, undefined, (id) => id === 'peer');
    const leave = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    await cache.earlier('peer');
    leave();
    await Promise.resolve();

    const back = cache.subscribe('peer', vi.fn());
    await vi.waitFor(() => expect(cache.get('peer').items.at(-1)?.seq).toBe(310));
    // The owner confirms the Focus and the window reads the thread again.
    cache.reread(['peer'], true);
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(4));
    await vi.waitFor(() => expect(cache.get('peer').loading).toBe(false));
    expect(cache.get('peer').before).toBe(101);
    expect(cache.get('peer').items).toHaveLength(210);
    expect(contiguous(cache, 'peer')).toBe(true);
    back();
  });

  it('reads back to a control the snapshot settled before continuing a peer range', async () => {
    const tool = item(1, { id: 'tool-1', threadId: 'peer', kind: 'tool', state: 'running' });
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(
        page(
          [tool, ...Array.from({ length: 99 }, (_, i) => item(i + 2, { threadId: 'peer' }))],
          null,
          'peer',
        ),
      )
      .mockResolvedValueOnce(
        page(
          Array.from({ length: 100 }, (_, i) => item(i + 11, { threadId: 'peer' })),
          11,
          'peer',
        ),
      );
    const cache = createTranscriptCache(fetch, undefined, (id) => id === 'peer');
    const leave = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    leave();
    await Promise.resolve();
    cache.reread(['peer'], true);
    cache.reconcileControls(['peer'], []);

    const back = cache.subscribe('peer', vi.fn());
    await vi.waitFor(() => expect(cache.get('peer').before).toBe(11));
    back();
  });

  it('reads back to a control the snapshot settled while a peer refresh was in flight', async () => {
    const tool = item(1, { id: 'tool-1', threadId: 'peer', kind: 'tool', state: 'running' });
    const latest = deferred<TranscriptPage>();
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(
        page(
          [tool, ...Array.from({ length: 99 }, (_, i) => item(i + 2, { threadId: 'peer' }))],
          null,
          'peer',
        ),
      )
      .mockReturnValueOnce(latest.promise);
    const cache = createTranscriptCache(fetch, undefined, (id) => id === 'peer');
    const leave = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    leave();
    await Promise.resolve();

    const back = cache.subscribe('peer', vi.fn());
    cache.reconcileControls(['peer'], []);
    latest.resolve(
      page(
        Array.from({ length: 100 }, (_, i) => item(i + 11, { threadId: 'peer' })),
        11,
        'peer',
      ),
    );
    await vi.waitFor(() => expect(cache.get('peer').before).toBe(11));
    back();
  });

  it('keeps a control the snapshot settled during a read out of the range that read certifies', async () => {
    const tool = item(1, { id: 'tool-1', threadId: 'peer', kind: 'tool', state: 'running' });
    const first = Array.from({ length: 99 }, (_, i) => item(i + 2, { threadId: 'peer' }));
    const refresh = deferred<TranscriptPage>();
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page([tool, ...first], null, 'peer'))
      .mockReturnValueOnce(refresh.promise)
      .mockResolvedValueOnce(
        page(
          Array.from({ length: 100 }, (_, i) => item(i + 11, { threadId: 'peer' })),
          11,
          'peer',
        ),
      );
    const cache = createTranscriptCache(fetch, undefined, (id) => id === 'peer');
    const leave = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    leave();
    await Promise.resolve();

    const back = cache.subscribe('peer', vi.fn());
    cache.reconcileControls(['peer'], []);
    cache.reread(['peer'], true);
    refresh.resolve(page([tool, ...first], null, 'peer'));
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(3));
    await vi.waitFor(() => expect(cache.get('peer').before).toBe(11));
    fetch.mockResolvedValueOnce(
      page(
        [{ ...tool, state: 'complete', text: 'final output' }, ...first.slice(0, 9)],
        null,
        'peer',
      ),
    );
    await cache.earlier('peer');
    expect(cache.get('peer').items.find((entry) => entry.id === 'tool-1')).toMatchObject({
      state: 'complete',
      text: 'final output',
    });
    back();
  });

  it('reads a control the snapshot settled after a continuing refresh back in on scroll', async () => {
    const tool = item(150, { id: 'tool-150', threadId: 'peer', kind: 'tool', state: 'running' });
    const loaded = Array.from({ length: 200 }, (_, i) =>
      i === 49 ? tool : item(101 + i, { threadId: 'peer' }),
    );
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page(loaded.slice(100), 201, 'peer'))
      .mockResolvedValueOnce(page(loaded.slice(0, 100), 101, 'peer'))
      .mockResolvedValueOnce(
        page(
          Array.from({ length: 100 }, (_, i) => item(211 + i, { threadId: 'peer' })),
          211,
          'peer',
        ),
      );
    const cache = createTranscriptCache(fetch, undefined, (id) => id === 'peer');
    const leave = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    await cache.earlier('peer');
    leave();
    await Promise.resolve();

    const back = cache.subscribe('peer', vi.fn());
    await vi.waitFor(() => expect(cache.get('peer').items.at(-1)?.seq).toBe(310));
    expect(cache.get('peer').before).toBe(101);
    cache.reconcileControls(['peer'], []);
    expect(cache.get('peer').before).toBe(151);
    fetch.mockResolvedValueOnce(
      page(
        Array.from({ length: 100 }, (_, i) =>
          i === 99
            ? { ...tool, state: 'complete' as const, text: 'final output' }
            : item(51 + i, { threadId: 'peer' }),
        ),
        51,
        'peer',
      ),
    );
    await cache.earlier('peer');
    expect(fetch).toHaveBeenLastCalledWith('peer', 151);
    expect(cache.get('peer').items.find((entry) => entry.id === 'tool-150')).toMatchObject({
      state: 'complete',
      text: 'final output',
    });
    back();
  });

  it('reads an older page again from the cursor a settled control moved while it was read', async () => {
    const tool = item(250, { id: 'tool-250', kind: 'tool', state: 'running' });
    const older = deferred<TranscriptPage>();
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(
        page(
          Array.from({ length: 100 }, (_, i) => (i === 49 ? tool : item(201 + i))),
          201,
        ),
      )
      .mockReturnValueOnce(older.promise);
    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('a', vi.fn());
    await cache.ensure('a');
    const reading = cache.earlier('a');
    cache.reconcileControls(['a'], []);
    expect(cache.get('a').before).toBe(251);
    fetch.mockResolvedValueOnce(
      page(
        Array.from({ length: 50 }, (_, i) =>
          i === 49 ? { ...tool, state: 'complete' as const, text: 'final output' } : item(201 + i),
        ),
        201,
      ),
    );
    older.resolve(
      page(
        Array.from({ length: 100 }, (_, i) => item(101 + i)),
        101,
      ),
    );
    await reading;
    await vi.waitFor(() => expect(cache.get('a').before).toBe(201));
    expect(fetch).toHaveBeenLastCalledWith('a', 251);
    expect(cache.get('a').items.map((entry) => entry.seq)).toEqual(
      Array.from({ length: 100 }, (_, i) => 201 + i),
    );
    expect(cache.get('a').items.find((entry) => entry.id === 'tool-250')?.state).toBe('complete');
    stop();
  });

  it('reads back an alert a linked host settled by discarding it before a peer refresh', async () => {
    const alert = item(150, {
      id: 'alert-150',
      threadId: 'peer',
      kind: 'system',
      state: 'pending',
    });
    const loaded = Array.from({ length: 200 }, (_, i) =>
      i === 49 ? alert : item(101 + i, { threadId: 'peer' }),
    );
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page(loaded.slice(100), 201, 'peer'))
      .mockResolvedValueOnce(page(loaded.slice(0, 100), 101, 'peer'))
      .mockResolvedValueOnce(
        page(
          Array.from({ length: 100 }, (_, i) => item(211 + i, { threadId: 'peer' })),
          211,
          'peer',
        ),
      );
    const cache = createTranscriptCache(fetch, undefined, (id) => id === 'peer');
    const leave = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    await cache.earlier('peer');
    leave();
    await Promise.resolve();
    cache.apply({ kind: 'retry', threadId: 'peer', discarded: ['alert-150'] } as RuntimeEvent);
    expect(cache.get('peer').before).toBe(151);

    const back = cache.subscribe('peer', vi.fn());
    await vi.waitFor(() => expect(cache.get('peer').before).toBe(211));
    fetch.mockResolvedValueOnce(
      page(
        Array.from({ length: 100 }, (_, i) =>
          i === 39 ? { ...alert, state: 'resolved' as const } : item(111 + i, { threadId: 'peer' }),
        ),
        111,
        'peer',
      ),
    );
    await cache.earlier('peer');
    expect(fetch).toHaveBeenLastCalledWith('peer', 211);
    expect(cache.get('peer').items.find((entry) => entry.id === 'alert-150')?.state).toBe(
      'resolved',
    );
    back();
  });

  it('reads back an alert a linked host discarded while a refresh read its settled copy', async () => {
    const alert = item(50, { id: 'alert-50', threadId: 'peer', kind: 'system', state: 'pending' });
    const refresh = deferred<TranscriptPage>();
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(
        page(
          Array.from({ length: 100 }, (_, i) =>
            i === 49 ? alert : item(i + 1, { threadId: 'peer' }),
          ),
          null,
          'peer',
        ),
      )
      .mockReturnValueOnce(refresh.promise);
    const cache = createTranscriptCache(fetch, undefined, (id) => id === 'peer');
    const stop = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    cache.reread(['peer'], true);
    cache.apply({ kind: 'retry', threadId: 'peer', discarded: ['alert-50'] } as RuntimeEvent);
    const settled = Array.from({ length: 110 }, (_, i) =>
      i === 49 ? { ...alert, state: 'resolved' as const } : item(i + 1, { threadId: 'peer' }),
    );
    refresh.resolve(page(settled, null, 'peer'));
    await vi.waitFor(() => expect(cache.get('peer').items.at(-1)?.seq).toBe(110));
    expect(cache.get('peer').before).toBe(51);
    fetch.mockResolvedValueOnce(page(settled.slice(0, 50), null, 'peer'));
    await cache.earlier('peer');
    expect(fetch).toHaveBeenLastCalledWith('peer', 51);
    expect(cache.get('peer').items.find((entry) => entry.id === 'alert-50')?.state).toBe(
      'resolved',
    );
    stop();
  });

  it('reads back an alert a linked host discarded during the first read of its thread', async () => {
    const alert = item(50, { id: 'alert-50', threadId: 'peer', kind: 'system', state: 'resolved' });
    const first = deferred<TranscriptPage>();
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockReturnValueOnce(first.promise);
    const cache = createTranscriptCache(fetch, undefined, (id) => id === 'peer');
    const stop = cache.subscribe('peer', vi.fn());
    const loading = cache.ensure('peer');
    cache.apply({ kind: 'retry', threadId: 'peer', discarded: ['alert-50'] } as RuntimeEvent);
    const all = Array.from({ length: 100 }, (_, i) =>
      i === 49 ? alert : item(i + 1, { threadId: 'peer' }),
    );
    first.resolve(page(all, null, 'peer'));
    await loading;
    expect(cache.get('peer').before).toBe(51);
    fetch.mockResolvedValueOnce(page(all.slice(0, 50), null, 'peer'));
    await cache.earlier('peer');
    expect(cache.get('peer').items.find((entry) => entry.id === 'alert-50')?.state).toBe(
      'resolved',
    );
    stop();
  });

  it('reads back a settled alert a linked host discarded from the cache before a refresh', async () => {
    const alert = item(150, {
      id: 'alert-150',
      threadId: 'peer',
      kind: 'system',
      state: 'resolved',
    });
    const loaded = Array.from({ length: 200 }, (_, i) =>
      i === 49 ? alert : item(101 + i, { threadId: 'peer' }),
    );
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page(loaded.slice(100), 201, 'peer'))
      .mockResolvedValueOnce(page(loaded.slice(0, 100), 101, 'peer'))
      .mockResolvedValueOnce(
        page(
          Array.from({ length: 100 }, (_, i) => item(211 + i, { threadId: 'peer' })),
          211,
          'peer',
        ),
      )
      .mockResolvedValueOnce(page(loaded.slice(10, 110), 111, 'peer'));
    const cache = createTranscriptCache(fetch, undefined, (id) => id === 'peer');
    const stop = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    await cache.earlier('peer');
    cache.apply({ kind: 'retry', threadId: 'peer', discarded: ['alert-150'] } as RuntimeEvent);
    expect(cache.get('peer').before).toBe(151);
    cache.reread(['peer']);
    await vi.waitFor(() => expect(cache.get('peer').items.at(-1)?.seq).toBe(310));
    expect(cache.get('peer').before).toBe(211);
    await cache.earlier('peer');
    expect(cache.get('peer').items.find((entry) => entry.id === 'alert-150')?.state).toBe(
      'resolved',
    );
    stop();
  });

  it('reopens above an alert a linked host raised and discarded while a refresh was read', async () => {
    const refresh = deferred<TranscriptPage>();
    const first = Array.from({ length: 100 }, (_, i) => item(i + 1, { threadId: 'peer' }));
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page(first, null, 'peer'))
      .mockReturnValueOnce(refresh.promise);
    const cache = createTranscriptCache(fetch, undefined, (id) => id === 'peer');
    const stop = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    cache.reread(['peer']);
    const alert = item(101, {
      id: 'alert-101',
      threadId: 'peer',
      kind: 'system',
      state: 'pending',
    });
    cache.applyLive('peer', alert);
    cache.applyLive('peer', item(102, { threadId: 'peer' }));
    cache.apply({ kind: 'retry', threadId: 'peer', discarded: ['alert-101'] } as RuntimeEvent);
    expect(cache.get('peer').before).toBe(102);
    refresh.resolve(page(first, null, 'peer'));
    await vi.waitFor(() => expect(cache.get('peer').loading).toBe(false));
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    await Promise.resolve();
    expect(cache.get('peer').before).toBe(102);
    fetch.mockResolvedValueOnce(
      page([...first, { ...alert, state: 'resolved' as const }], null, 'peer'),
    );
    await cache.earlier('peer');
    expect(fetch).toHaveBeenLastCalledWith('peer', 102);
    expect(cache.get('peer').items.map((entry) => entry.seq)).toEqual(
      Array.from({ length: 102 }, (_, i) => i + 1),
    );
    expect(cache.get('peer').items.find((entry) => entry.id === 'alert-101')?.state).toBe(
      'resolved',
    );
    stop();
  });

  it('keeps an answered question and its answer when a settled control reopens the range', async () => {
    const question = item(50, {
      id: 'q-50',
      kind: 'question',
      state: 'resolved',
      request: {
        id: 'req-50',
        question: true,
        questions: [
          {
            id: 'q1',
            question: 'Ship?',
            options: [],
            multiple: false,
            answer: { selected: [], text: 'Yes' },
          },
        ],
      },
    });
    const tool = item(150, { id: 'tool-150', kind: 'tool', state: 'running' });
    const cache = createTranscriptCache(async () => ({
      threadId: 'a',
      items: Array.from({ length: 200 }, (_, i) => (i === 49 ? tool : item(101 + i))),
      related: [question],
      before: 101,
    }));
    const stop = cache.subscribe('a', vi.fn());
    await cache.ensure('a');
    cache.reconcileControls(['a'], []);
    expect(cache.get('a').before).toBe(151);
    expect(cache.get('a').items.some((entry) => entry.id === 'q-50')).toBe(true);
    expect(cache.get('a').items.some((entry) => entry.seq === 120)).toBe(true);
    stop();
  });

  it('does not count an empty peer page as current while checking for work done elsewhere', async () => {
    const next = deferred<TranscriptPage>();
    const read = vi.fn().mockResolvedValueOnce(page([])).mockReturnValueOnce(next.promise);
    const cache = createTranscriptCache(read, undefined, () => true);
    const leave = cache.subscribe('a', vi.fn());
    expect(cache.knownEmpty('a')).toBe(false);
    await cache.ensure('a');
    expect(cache.knownEmpty('a')).toBe(true);
    leave();
    await Promise.resolve();
    expect(cache.knownEmpty('a')).toBe(false);
    const stop = cache.subscribe('a', vi.fn());
    const refresh = cache.ensure('a');
    expect(cache.knownEmpty('a')).toBe(false);
    next.resolve(page([item(1)]));
    await refresh;
    expect(cache.knownEmpty('a')).toBe(false);
    stop();
  });

  it('refreshes a warm peer thread on revisit after transcript-stale without showing a loading state', async () => {
    const first = item(1, { threadId: 'peer', kind: 'user', text: 'Run checks' });
    const finalReply = item(2, {
      threadId: 'peer',
      kind: 'assistant',
      text: 'All checks passed.',
      reply: true,
    });
    const secondFetch = deferred<TranscriptPage>();
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page([first], null, 'peer'))
      .mockReturnValueOnce(secondFetch.promise);
    const cache = createTranscriptCache(fetch, undefined, (id) => id === 'peer');

    // Visit peer thread once (warm in cache), then switch away.
    const leave = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    expect(cache.get('peer').items.map((entry) => entry.id)).toEqual(['item-1']);
    leave();
    await Promise.resolve();

    // Hub defers items under PEER_TAIL and emits river-pilot-transcript-stale -> reread(['peer']).
    // Unsubscribed thread stays silent (0 background RPCs).
    cache.reread(['peer']);
    expect(fetch).toHaveBeenCalledTimes(1);

    // Revisit: warm items stay visible immediately (no loading flash), while fresh page loads.
    const listener = vi.fn();
    const rejoin = cache.subscribe('peer', listener);
    void cache.ensure('peer');
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(cache.get('peer').loaded).toBe(true);
    expect(cache.get('peer').loading).toBe(false);
    expect(cache.get('peer').items.map((entry) => entry.id)).toEqual(['item-1']);

    secondFetch.resolve(page([first, finalReply], null, 'peer'));
    await vi.waitFor(() =>
      expect(cache.get('peer').items.map((entry) => entry.text)).toEqual([
        'Run checks',
        'All checks passed.',
      ]),
    );
    rejoin();
  });

  it('belt-and-braces: refreshes warm peer thread on revisit even against an older hub without transcript-stale, without double-fetching in StrictMode or touching local threads', async () => {
    const peerInitial = item(1, { threadId: 'peer', kind: 'user', text: 'Prompt' });
    const peerReply = item(2, { threadId: 'peer', kind: 'assistant', text: 'Done!' });
    const localInitial = item(1, { threadId: 'local', kind: 'user', text: 'Local prompt' });
    const fetch = vi.fn(async (threadId: string) => {
      if (threadId === 'local') return page([localInitial], null, 'local');
      return fetch.mock.calls.filter(([id]) => id === 'peer').length === 1
        ? page([peerInitial], null, 'peer')
        : page([peerInitial, peerReply], null, 'peer');
    });
    const cache = createTranscriptCache(fetch, undefined, (id) => id === 'peer');

    // Load both a local and a peer thread.
    const stopLocal = cache.subscribe('local', vi.fn());
    await cache.ensure('local');
    const stopPeer = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    expect(fetch).toHaveBeenCalledTimes(2);

    // StrictMode synchronous unmount + remount must NOT trigger an extra fetch for peer thread.
    stopPeer();
    const strictRemount = cache.subscribe('peer', vi.fn());
    await Promise.resolve();
    await cache.ensure('peer');
    expect(fetch).toHaveBeenCalledTimes(2);

    // Real switch away from both threads (microtask flushes while unsubscribed).
    stopLocal();
    strictRemount();
    await Promise.resolve();

    // Old hub emits only a thread-status row (no river-pilot-transcript-stale) while away.
    cache.apply({
      kind: 'thread',
      threadId: 'peer',
      thread: { id: 'peer', status: 'idle' } as Thread,
    });
    expect(fetch).toHaveBeenCalledTimes(2);

    // Revisiting local thread uses the warm cache with 0 RPCs.
    const rejoinLocal = cache.subscribe('local', vi.fn());
    await cache.ensure('local');
    expect(fetch).toHaveBeenCalledTimes(2);

    // Revisiting peer thread refreshes in background and brings the completed reply.
    const rejoinPeer = cache.subscribe('peer', vi.fn());
    await cache.ensure('peer');
    await vi.waitFor(() =>
      expect(cache.get('peer').items.map((entry) => entry.text)).toEqual(['Prompt', 'Done!']),
    );
    expect(fetch).toHaveBeenCalledTimes(3);
    rejoinLocal();
    rejoinPeer();
  });

  it('refreshes a currently subscribed peer thread immediately when reread arrives (split view / post-Focus confirmation)', async () => {
    const first = item(1, { threadId: 'split-peer', kind: 'user', text: 'Working' });
    const reply = item(2, { threadId: 'split-peer', kind: 'assistant', text: 'Completed reply' });
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page([first], null, 'split-peer'))
      .mockResolvedValueOnce(page([first, reply], null, 'split-peer'));
    const cache = createTranscriptCache(fetch, undefined, (id) => id === 'split-peer');

    const stop = cache.subscribe('split-peer', vi.fn());
    await cache.ensure('split-peer');
    expect(cache.get('split-peer').items).toHaveLength(1);

    // `river-pilot-transcript-stale` triggers `reread(['split-peer'])` while subscribed.
    cache.reread(['split-peer']);
    await vi.waitFor(() =>
      expect(cache.get('split-peer').items.map((entry) => entry.text)).toEqual([
        'Working',
        'Completed reply',
      ]),
    );
    expect(fetch).toHaveBeenCalledTimes(2);
    stop();
  });

  it('marks a newly created provisional peer thread for refresh when left before confirmed()', async () => {
    const first = item(1, { threadId: 'new-peer', kind: 'user', text: 'First prompt' });
    const reply = item(2, { threadId: 'new-peer', kind: 'assistant', text: 'Finished!' });
    const fetch = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page([first, reply], null, 'new-peer'));
    const peerIds = new Set<string>();
    const cache = createTranscriptCache(
      fetch,
      undefined,
      (id, host) => peerIds.has(id) || (host !== undefined && host !== 'local-host'),
    );

    // Provisional thread created on desktop (`held: true`, `loaded: true`, `items: []`).
    cache.created('new-peer');
    const leave = cache.subscribe('new-peer', vi.fn());
    expect(cache.get('new-peer').items).toEqual([]);
    expect(cache.get('new-peer').loaded).toBe(true);

    // User switches away before `workflow create` resolves (no background events yet).
    leave();
    await Promise.resolve();
    peerIds.add('new-peer');

    // `confirmed()` clears `held` and marks the unsubscribed peer entry `needsRefresh` (0 eager RPCs).
    cache.confirmed('new-peer');
    expect(fetch).toHaveBeenCalledTimes(0);

    // Revisit refreshes in background and shows the completed reply instead of staying empty.
    const rejoin = cache.subscribe('new-peer', vi.fn());
    await cache.ensure('new-peer');
    await vi.waitFor(() =>
      expect(cache.get('new-peer').items.map((entry) => entry.text)).toEqual([
        'First prompt',
        'Finished!',
      ]),
    );
    expect(fetch).toHaveBeenCalledTimes(1);
    rejoin();
  });
  it('rebuilds only the latest page when a copying fork finishes in tail mode without replaying from seq 1', async () => {
    const latest = Array.from({ length: 100 }, (_, i) => item(201 + i, { threadId: 'fork' }));
    const fetchPage = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page([], null, 'fork'))
      .mockResolvedValueOnce(page(latest, 201, 'fork'));
    const cache = createTranscriptCache(fetchPage);
    const copyingFork = {
      id: 'fork',
      forkedFrom: { threadId: 'source', eventSeq: 300 },
      setup: { state: 'preparing', detail: 'Copying history' },
    } as Thread;
    const readyFork = {
      id: 'fork',
      forkedFrom: { threadId: 'source', eventSeq: 300 },
    } as Thread;

    cache.applyRows({ ...changes([]), threads: [copyingFork] });
    // Startup/background prefetch skips a fork still copying its history.
    await cache.prefetch(['fork']);
    expect(fetchPage).toHaveBeenCalledTimes(0);

    // Even if an entry was already opened mid-copy (floor === null), streamed
    // bulk-copied rows from an older daemon are ignored rather than replayed from seq 1.
    await cache.ensure('fork');
    expect(cache.get('fork').items).toEqual([]);
    cache.applyRows(
      changes(Array.from({ length: 100 }, (_, i) => item(1 + i, { threadId: 'fork' }))),
    );
    cache.applyRows(
      changes(Array.from({ length: 100 }, (_, i) => item(101 + i, { threadId: 'fork' }))),
    );
    expect(cache.get('fork').items).toEqual([]);

    // Once `setup` clears, the cache rebuilds from only the latest page (even if
    // the same batch carried trailing copied items).
    cache.applyRows({
      ...changes(Array.from({ length: 100 }, (_, i) => item(201 + i, { threadId: 'fork' }))),
      threads: [readyFork],
    });
    await vi.waitFor(() => expect(cache.get('fork').items).toHaveLength(100));
    expect(cache.get('fork').before).toBe(201);
    expect(cache.get('fork').items[0]?.seq).toBe(201);
    expect(cache.get('fork').items.at(-1)?.seq).toBe(300);
    expect(fetchPage).toHaveBeenCalledTimes(2);

    // Live items after fork completion append normally.
    cache.applyRows(changes([item(301, { threadId: 'fork', text: 'New reply' })]));
    expect(cache.get('fork').items).toHaveLength(101);
    expect(cache.get('fork').items.at(-1)?.seq).toBe(301);
  });

  it('drops mid-copy older items when a fork completes via runtime event', async () => {
    const partial = Array.from({ length: 80 }, (_, i) => item(1 + i, { threadId: 'fork' }));
    const latest = Array.from({ length: 100 }, (_, i) => item(51 + i, { threadId: 'fork' }));
    const fetchPage = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page(partial, null, 'fork'))
      .mockResolvedValueOnce(page(latest, 51, 'fork'));
    const cache = createTranscriptCache(fetchPage);
    await cache.ensure('fork');
    expect(cache.get('fork').items).toHaveLength(80);
    expect(cache.get('fork').before).toBeNull();

    cache.apply({
      kind: 'thread',
      threadId: 'fork',
      thread: { id: 'fork', forkedFrom: { threadId: 'source', eventSeq: 150 } } as Thread,
      items: [],
    });
    await vi.waitFor(() => expect(cache.get('fork').before).toBe(51));
    expect(cache.get('fork').items).toHaveLength(100);
    expect(cache.get('fork').items[0]?.seq).toBe(51);
    expect(cache.get('fork').items.at(-1)?.seq).toBe(150);
  });

  it('clears readThrough before the queued fork rebuild when completion arrives with the first page still pending', async () => {
    const partial = Array.from({ length: 80 }, (_, i) => item(1 + i, { threadId: 'fork' }));
    const latest = Array.from({ length: 100 }, (_, i) => item(51 + i, { threadId: 'fork' }));
    const firstPage = deferred<TranscriptPage>();
    const fetchPage = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockReturnValueOnce(firstPage.promise)
      .mockResolvedValueOnce(page(latest, 51, 'fork'));
    const cache = createTranscriptCache(fetchPage);
    const pending = cache.ensure('fork');

    // Fork completion arrives while the first mid-copy page is still in flight.
    cache.apply({
      kind: 'thread',
      threadId: 'fork',
      thread: { id: 'fork', forkedFrom: { threadId: 'source', eventSeq: 150 } } as Thread,
      items: [],
    });

    // The delayed mid-copy page resolves with items 1..80 (setting readThrough = 80),
    // and the queued rebuild must still drop 1..50 and keep only 51..150.
    firstPage.resolve(page(partial, null, 'fork'));
    await pending;
    await vi.waitFor(() => expect(cache.get('fork').before).toBe(51));
    expect(cache.get('fork').items).toHaveLength(100);
    expect(cache.get('fork').items[0]?.seq).toBe(51);
    expect(cache.get('fork').items.at(-1)?.seq).toBe(150);
    expect(fetchPage).toHaveBeenCalledTimes(2);
  });

  it('reconciles copying state from a peer snapshot after a missed completion event so live messages are accepted', async () => {
    const latest = [item(10, { threadId: 'peer-fork' }), item(11, { threadId: 'peer-fork' })];
    const fetchPage = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page([], null, 'peer-fork'))
      .mockResolvedValueOnce(page(latest, null, 'peer-fork'));
    const cache = createTranscriptCache(fetchPage, undefined, (id) => id === 'peer-fork');
    const copyingPeer = {
      id: 'peer-fork',
      host: 'remote',
      forkedFrom: { threadId: 'source', eventSeq: 11 },
      setup: { state: 'preparing', detail: 'Copying history' },
    } as Thread;
    const readyPeer = {
      id: 'peer-fork',
      host: 'remote',
      forkedFrom: { threadId: 'source', eventSeq: 11 },
    } as Thread;

    // Seed from initial snapshot while copying: prefetch and mid-copy events are skipped.
    cache.reconcileCopying([copyingPeer]);
    await cache.prefetch(['peer-fork']);
    expect(fetchPage).toHaveBeenCalledTimes(0);

    await cache.ensure('peer-fork');
    cache.apply({
      kind: 'item',
      threadId: 'peer-fork',
      item: item(1, { threadId: 'peer-fork', text: 'Copied chunk' }),
    });
    expect(cache.get('peer-fork').items).toEqual([]);

    // Window disconnects and misses fork completion; reconnect delivers an authoritative peer snapshot.
    cache.reconcileCopying([readyPeer]);
    await vi.waitFor(() => expect(cache.get('peer-fork').items).toHaveLength(2));
    expect(fetchPage).toHaveBeenCalledTimes(2);

    // Subsequent live item and notification events must not be suppressed.
    cache.apply({
      kind: 'item',
      threadId: 'peer-fork',
      item: item(12, { threadId: 'peer-fork', text: 'Live after reconnect' }),
    });
    cache.apply({
      kind: 'notification',
      threadId: 'peer-fork',
      item: item(13, { threadId: 'peer-fork', text: 'Live notice', notification: true }),
    });
    expect(cache.get('peer-fork').items.map((entry) => entry.seq)).toEqual([10, 11, 12, 13]);
  });

  it('rebuilds a peer fork when thread completion arrives without an items array', async () => {
    const latest = [item(50, { threadId: 'peer-fork' }), item(51, { threadId: 'peer-fork' })];
    const fetchPage = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(page([], null, 'peer-fork'))
      .mockResolvedValueOnce(page(latest, 50, 'peer-fork'));
    const cache = createTranscriptCache(fetchPage, undefined, (id) => id === 'peer-fork');
    const copyingPeer = {
      id: 'peer-fork',
      host: 'remote',
      forkedFrom: { threadId: 'source', eventSeq: 51 },
      setup: { state: 'preparing', detail: 'Copying history' },
    } as Thread;
    const readyPeer = {
      id: 'peer-fork',
      host: 'remote',
      forkedFrom: { threadId: 'source', eventSeq: 51 },
    } as Thread;

    cache.apply({ kind: 'thread', threadId: 'peer-fork', thread: copyingPeer });
    await cache.ensure('peer-fork');
    expect(cache.get('peer-fork').items).toEqual([]);

    // Peer tail completion emits a thread event without `items`.
    cache.apply({ kind: 'thread', threadId: 'peer-fork', thread: readyPeer });
    await vi.waitFor(() => expect(cache.get('peer-fork').items).toHaveLength(2));
    expect(fetchPage).toHaveBeenCalledTimes(2);
    expect(cache.get('peer-fork').before).toBe(50);
  });

  it('shows a forkPreview page immediately and replaces source seqs once copying finishes', async () => {
    const preview = [item(50, { threadId: 'fork', text: 'Source latest' })];
    const copied = [item(500, { threadId: 'fork', text: 'Copied latest' })];
    const fetchPage = vi
      .fn<(threadId: string, before?: number) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce({ ...page(preview, null, 'fork'), forkPreview: true })
      .mockResolvedValueOnce(page(copied, 490, 'fork'));
    const cache = createTranscriptCache(fetchPage);
    const readyFork = {
      id: 'fork',
      forkedFrom: { threadId: 'source', eventSeq: 50 },
    } as Thread;

    // Even if the cache has not seen the copying thread row yet, forkPreview renders immediately
    // with before: null so earlier-page pagination stays disabled until completion.
    await cache.ensure('fork');
    expect(cache.get('fork').forkPreview).toBe(true);
    expect(cache.get('fork').before).toBeNull();
    expect(cache.get('fork').items.map((entry) => entry.seq)).toEqual([50]);
    await cache.earlier('fork');
    expect(fetchPage).toHaveBeenCalledTimes(1);

    // When the fork finishes copying, rebuildFork replaces the source-seq preview cleanly
    // and restores the fork's own before cursor.
    cache.apply({ kind: 'thread', threadId: 'fork', thread: readyFork });
    await vi.waitFor(() =>
      expect(cache.get('fork').items.map((entry) => entry.seq)).toEqual([500]),
    );
    expect(cache.get('fork').forkPreview).toBeUndefined();
    expect(cache.get('fork').before).toBe(490);
    expect(fetchPage).toHaveBeenCalledTimes(2);
  });
});

describe('transcript item merge', () => {
  it('replaces only the streamed item without mutating its input or accepting stale replay', () => {
    const current = [item(1), item(2, { state: 'running' }), item(3)];
    const result = applyTranscriptEvent(current, {
      kind: 'item',
      threadId: 'a',
      item: item(2, { text: 'Finished', seq: 200 }),
    });
    expect(result[0]).toBe(current[0]);
    expect(result[2]).toBe(current[2]);
    expect(result[1]).toMatchObject({ seq: 2, text: 'Finished' });
    expect(current[1].state).toBe('running');
    expect(
      applyTranscriptEvent(result, {
        kind: 'item',
        threadId: 'a',
        item: item(2, { state: 'running' }),
      }),
    ).toBe(result);
  });

  it('sorts an item that receives its first sequence number', () => {
    const current = [item(2), item(1, { seq: undefined, state: 'running' })];
    expect(
      applyTranscriptEvent(current, { kind: 'item', threadId: 'a', item: item(1) }).map(
        (value) => value.seq,
      ),
    ).toEqual([1, 2]);
  });

  it('preserves immutable order, timestamps and resolved controls across stale replay', () => {
    const resolved = item(1, { kind: 'question', state: 'resolved', at: '2026-01-01T00:00:00Z' });
    const result = mergeItems(
      [resolved, item(2, { at: resolved.at })],
      [
        { ...resolved, state: 'pending' },
        item(2, { seq: 99, text: 'Updated', at: '2026-01-02T00:00:00Z' }),
      ],
    );
    expect(result[0]).toBe(resolved);
    expect(result[1]).toMatchObject({ seq: 2, text: 'Updated', at: resolved.at });
  });
});

describe('startup metadata', () => {
  it('counts alert transitions without retaining ordinary background transcript bodies', () => {
    const alert = item(1, { kind: 'system' });
    let state: Snapshot = {
      alerts: { a: 1 },
      activity: {},
      queued: [],
      threads: [],
      items: [alert],
    };
    expect(applyMetadataEvent(state, { kind: 'item', threadId: 'a', item: item(200) })).toBe(state);
    state = applyMetadataEvent(state, {
      kind: 'item',
      threadId: 'a',
      item: { ...alert, state: 'resolved' },
    });
    expect(state.alerts).toEqual({});
    expect(applyMetadataEvent(state, { kind: 'item', threadId: 'a', item: alert })).toBe(state);
    const unknownResolved = item(2, { kind: 'system', state: 'resolved' });
    state = applyMetadataEvent(state, { kind: 'item', threadId: 'a', item: unknownResolved });
    expect(state.alerts).toEqual({});
    state = applyMetadataEvent(state, {
      kind: 'item',
      threadId: 'a',
      item: item(3, { kind: 'system' }),
    });
    expect(state.alerts).toEqual({ a: 1 });
    expect(state.items).toHaveLength(3);
  });

  it('drops older cached inherited pages and discards in-flight earlier pages on resetCache reread', async () => {
    const owned = Array.from({ length: 100 }, (_, index) => item(index + 101));
    const earlierPending = deferred<TranscriptPage>();
    const fetch = vi
      .fn()
      // Initial latest page (100 owned items, cursor pointing into inherited parent)
      .mockResolvedValueOnce(page(owned, 101, 'fork'))
      // Loaded older inherited page (parent seqs 1..2)
      .mockResolvedValueOnce(page([item(1, { text: 'secret-parent' }), item(2)], null, 'fork'))
      // Rebuild after resetCache: latest page overlaps readThrough, parent now private/deleted (before: null)
      .mockResolvedValueOnce(page(owned, null, 'fork'))
      // Next test: initial latest page with cursor
      .mockResolvedValueOnce(page(owned, 101, 'fork2'))
      // In-flight earlier() request carrying revoked parent items
      .mockReturnValueOnce(earlierPending.promise)
      // Queued rebuild after resetCache while earlier() was in flight
      .mockResolvedValueOnce(page(owned, null, 'fork2'));
    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('fork', vi.fn());

    // 1. Multi-page cache: >100 items loaded across fork + parent; resetCache drops parent items.
    await cache.ensure('fork');
    await cache.earlier('fork');
    expect(
      cache
        .get('fork')
        .items.map((entry) => entry.seq)
        .slice(0, 2),
    ).toEqual([1, 2]);
    cache.reread(['fork'], true, true);
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(3));
    expect(cache.get('fork').items.map((entry) => entry.seq)).toEqual(owned.map((i) => i.seq));
    expect(cache.get('fork').before).toBeNull();
    stop();

    // 2. In-flight earlier() request is discarded when resetCache fires before it resolves.
    const stop2 = cache.subscribe('fork2', vi.fn());
    await cache.ensure('fork2');
    const inFlight = cache.earlier('fork2');
    await Promise.resolve();
    cache.reread(['fork2'], true, true);
    earlierPending.resolve(page([item(1, { text: 'revoked-in-flight' })], null, 'fork2'));
    await inFlight;
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(6));
    expect(cache.get('fork2').items.some((entry) => entry.text === 'revoked-in-flight')).toBe(
      false,
    );
    expect(cache.get('fork2').items.map((entry) => entry.seq)).toEqual(owned.map((i) => i.seq));
    expect(cache.get('fork2').before).toBeNull();
    stop2();

    // 3. Outstanding latest-page request started before resetCache is discarded
    //    even if the queued rebuild fails, so revoked ancestor content is never shown.
    const latestPending = deferred<TranscriptPage>();
    const fetch3 = vi
      .fn()
      .mockReturnValueOnce(latestPending.promise)
      .mockRejectedValueOnce(new Error('offline during rebuild'));
    const cache3 = createTranscriptCache(fetch3);
    const stop3 = cache3.subscribe('fork3', vi.fn());
    const initialLoad = cache3.ensure('fork3');
    await Promise.resolve();
    cache3.reread(['fork3'], true, true);
    latestPending.resolve(page([item(1, { text: 'revoked-latest' }), item(2)], null, 'fork3'));
    await initialLoad;
    await vi.waitFor(() => expect(fetch3).toHaveBeenCalledTimes(2));
    await Promise.resolve();
    expect(cache3.get('fork3').items.some((entry) => entry.text === 'revoked-latest')).toBe(false);
    stop3();
  });

  const parentPages = (threadId: string, before?: number) =>
    before
      ? page(
          [item(1, { originThreadId: 'parent' }), item(2, { originThreadId: 'parent' })],
          null,
          threadId,
        )
      : page(
          Array.from({ length: 100 }, (_, index) => item(index + 101)),
          101,
          threadId,
        );
  const fork = { id: 'fork', forkedFrom: { threadId: 'parent', eventSeq: 1 } };

  it.each([
    ['only refreshes a fork', { inherited: [] }, 1],
    ['names a fork whose inherited history changed', { inherited: ['fork'] }, 101],
    ['comes from a daemon that does not say why', {}, 101],
  ])(
    'a stale notice that %s keeps every page of another thread, and inherited ones only if nothing changed there',
    async (_name, notice, oldest) => {
      const cache = createTranscriptCache(vi.fn(async (id, before) => parentPages(id, before)));
      const first = (id: string) => cache.get(id).items[0].seq;
      const stops = ['own', 'fork'].map((id) => cache.subscribe(id, vi.fn()));
      for (const id of ['own', 'fork']) {
        await cache.ensure(id);
        await cache.earlier(id);
        expect(first(id)).toBe(1);
      }
      rereadStale(cache, [{ id: 'own' }, fork], { threads: ['own', 'fork'], ...notice });
      expect(first('fork')).toBe(oldest);
      await new Promise((resolve) => setTimeout(resolve));
      expect(first('fork')).toBe(oldest);
      expect(cache.get('fork').before).toBe(oldest === 1 ? null : 101);
      expect(first('own')).toBe(1);
      expect(cache.get('own').before).toBeNull();
      stops.forEach((stop) => stop());
    },
  );

  it('a warm fork nobody shows drops changed inherited history before it is opened again', async () => {
    const cache = createTranscriptCache(vi.fn(async (id, before) => parentPages(id, before)));
    await cache.ensure('fork');
    await cache.earlier('fork');
    rereadStale(cache, [fork], { threads: ['fork'], inherited: ['fork'] });
    expect(cache.get('fork').loaded).toBe(true);
    expect(cache.get('fork').items.some((entry) => entry.originThreadId)).toBe(false);
  });
});
