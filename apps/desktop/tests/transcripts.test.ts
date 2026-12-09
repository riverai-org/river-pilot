import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  applyTranscriptEvent,
  createTranscriptCache,
  mergeItems,
  shouldStartupPrefetch,
  type TranscriptPage,
} from '../src/transcripts';
import { applyMetadataEvent } from '../src/state';
import type { Changes } from '../src/rows';
import type { Item, Snapshot, Thread } from '../src/types';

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
    const cache = createTranscriptCache(fetch);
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

  it('trims an idle thread that grew past its latest page back to the newest 150 items while keeping open controls', async () => {
    const fetch = vi.fn(async (_threadId: string, before?: number) => {
      if (before === undefined) {
        return page(
          Array.from({ length: 100 }, (_, i) =>
            i === 0 ? item(201, { kind: 'approval', state: 'pending' }) : item(201 + i),
          ),
          201,
        );
      }
      return page(
        Array.from({ length: 100 }, (_, i) => item(before - 100 + i)),
        before - 100 > 0 ? before - 100 : null,
      );
    });
    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('a', vi.fn());
    await cache.ensure('a');
    // Append 120 newer items while subscribed so the cache holds 220 items.
    for (let seq = 301; seq <= 420; seq++) cache.applyRows(changes([item(seq)]));
    expect(cache.get('a').items).toHaveLength(220);

    // Once all subscribers leave, the cache trims to the newest 150 items plus the open approval.
    stop();
    await Promise.resolve();
    const trimmed = cache.get('a');
    expect(trimmed.loaded).toBe(true);
    expect(trimmed.items[0]).toMatchObject({ id: 'item-201', kind: 'approval', state: 'pending' });
    expect(trimmed.items).toHaveLength(151);
    expect(trimmed.items[1].seq).toBe(271);
    expect(trimmed.items.at(-1)?.seq).toBe(420);
    expect(trimmed.before).toBe(271);

    // Scrolling up resumes cleanly from the trimmed cursor.
    await cache.earlier('a');
    expect(fetch).toHaveBeenLastCalledWith('a', 271);
  });

  it('retains a resolved question whose answer has not been persisted as a user row yet', async () => {
    const queuedQuestion = item(50, {
      id: 'q-queued',
      kind: 'question',
      state: 'resolved',
      request: {
        id: 'req-1',
        question: true,
        questions: [
          {
            id: 'q1',
            question: 'Proceed?',
            options: [],
            multiple: false,
            answer: { selected: [], text: 'Yes' },
          },
        ],
      },
    });
    const fetch = vi.fn(async () => ({
      threadId: 'a',
      items: Array.from({ length: 100 }, (_, i) => item(201 + i)),
      related: [queuedQuestion],
      before: 201,
    }));
    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('a', vi.fn());
    await cache.ensure('a');
    for (let seq = 301; seq <= 360; seq++) cache.applyRows(changes([item(seq)]));
    expect(cache.get('a').items.some((entry) => entry.id === 'q-queued')).toBe(true);

    // Switch away and back: the queued answer's question is still retained.
    stop();
    await Promise.resolve();
    expect(cache.get('a').items.some((entry) => entry.id === 'q-queued')).toBe(true);

    // Once the persisted user-answer row ages out past the tail, the old question trims away.
    const rejoin = cache.subscribe('a', vi.fn());
    cache.applyRows(changes([item(361, { kind: 'user', answerTo: 'q-queued', text: 'Yes' })]));
    for (let seq = 362; seq <= 520; seq++) cache.applyRows(changes([item(seq)]));
    rejoin();
    await Promise.resolve();
    expect(cache.get('a').items.some((entry) => entry.id === 'q-queued')).toBe(false);
  });

  it('populates latestReplyId when trimming a one-page thread whose report aged out of the tail', async () => {
    // Initial transcript fits on one page (`before: null`, server omits `latestReplyId`).
    const report = item(1, {
      id: 'report-1',
      kind: 'assistant',
      reply: true,
      text: 'Latest report for user',
    });
    const fetch = vi.fn(async () => ({
      threadId: 'a',
      items: [report, item(2)],
      before: null,
    }));
    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('a', vi.fn());
    await cache.ensure('a');
    expect(cache.get('a').latestReplyId).toBeUndefined();

    // 160 work items arrive after the report while the thread is open.
    for (let seq = 3; seq <= 162; seq++) cache.applyRows(changes([item(seq)]));
    // Switch away: report-1 is trimmed, `before` becomes 13, and `latestReplyId` records report-1.
    stop();
    await Promise.resolve();
    const trimmed = cache.get('a');
    expect(trimmed.items).toHaveLength(150);
    expect(trimmed.items.some((entry) => entry.id === 'report-1')).toBe(false);
    expect(trimmed.before).toBe(13);
    expect(trimmed.latestReplyId).toBe('report-1');

    // A newer notification arriving later updates `latestReplyId` when it trims too.
    const rejoin = cache.subscribe('a', vi.fn());
    cache.applyRows(
      changes([
        item(163, {
          id: 'notice-2',
          kind: 'assistant',
          notification: true,
          text: 'Updated notice',
        }),
      ]),
    );
    for (let seq = 164; seq <= 330; seq++) cache.applyRows(changes([item(seq)]));
    rejoin();
    await Promise.resolve();
    expect(cache.get('a').latestReplyId).toBe('notice-2');
    expect(cache.get('a').before).toBe(181);
  });

  it('never moves before backward to an off-page item seq when trimming', async () => {
    // 55 off-page items (seq 1..55, below `before = 501`) plus a 100-item latest page (seq 501..600):
    // seq 1 is a completed tool (droppable), seq 2..55 are pending approvals (retained).
    const offPage = [
      item(1, { kind: 'tool', state: 'complete' }),
      ...Array.from({ length: 54 }, (_, i) => item(i + 2, { kind: 'approval', state: 'pending' })),
    ];
    const latestPage = Array.from({ length: 100 }, (_, i) => item(501 + i));
    const fetch = vi.fn(async () => ({
      threadId: 'a',
      items: latestPage,
      related: offPage,
      before: 501,
    }));
    const cache = createTranscriptCache(fetch);
    const stop = cache.subscribe('a', vi.fn());
    await cache.ensure('a');
    expect(cache.get('a').items).toHaveLength(155);

    stop();
    await Promise.resolve();
    const trimmed = cache.get('a');
    // seq 1 dropped; `before` must stay at 501 (not move backward to off-page seq 6).
    expect(trimmed.before).toBe(501);
    expect(trimmed.items.some((entry) => entry.id === 'item-1')).toBe(false);
    expect(trimmed.items.some((entry) => entry.id === 'item-2')).toBe(true);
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
});
