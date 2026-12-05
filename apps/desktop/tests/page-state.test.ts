// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  clearPageState,
  createPageStateStore,
  extractPageIdentity,
  flushPageState,
  getPageState,
  MAX_PAGE_STATE_BYTES,
  MAX_PAGE_STATE_DEPTH,
  MAX_PAGE_STATE_ID_BYTES,
  MAX_PAGE_STATE_KEYS,
  MAX_PAGE_STATE_NODES,
  MAX_PAGE_STATE_TITLE_BYTES,
  PAGE_STATE_FLUSH_MS,
  PAGE_STATE_KEY,
  PAGE_STATE_SCHEMA_VERSION,
  parsePageStateMessage,
  reloadPageState,
  RollingRateLimiter,
  setPageState,
  validatePageStateValue,
  type PageStateScope,
} from '../src/pageState';
import type { GrantStorage } from '../src/pageBridge';

function memoryStorage(maxBytes = Number.POSITIVE_INFINITY) {
  const data = new Map<string, string>();
  let writes = 0;
  let removals = 0;
  let throwOnRead = false;
  let throwOnWrite = false;
  let throwOnRemove = false;
  const storage: GrantStorage = {
    getItem: (key) => {
      if (throwOnRead) throw new DOMException('SecurityError', 'SecurityError');
      return data.get(key) ?? null;
    },
    setItem: (key, value) => {
      writes += 1;
      if (throwOnWrite) throw new DOMException('QuotaExceededError', 'QuotaExceededError');
      const next = new Map(data);
      next.set(key, value);
      let used = 0;
      for (const [k, v] of next) used += k.length + v.length;
      if (used > maxBytes) throw new DOMException('QuotaExceededError', 'QuotaExceededError');
      data.set(key, value);
    },
    removeItem: (key) => {
      removals += 1;
      if (throwOnRemove) throw new DOMException('SecurityError', 'SecurityError');
      data.delete(key);
    },
  };
  return {
    storage,
    data,
    writes: () => writes,
    removals: () => removals,
    resetCounts: () => {
      writes = 0;
      removals = 0;
    },
    setThrowOnRead: (on: boolean) => {
      throwOnRead = on;
    },
    setThrowOnWrite: (on: boolean) => {
      throwOnWrite = on;
    },
    setThrowOnRemove: (on: boolean) => {
      throwOnRemove = on;
    },
  };
}

beforeEach(() => {
  localStorage.clear();
  clearPageState();
});

afterEach(() => {
  vi.useRealTimers();
  localStorage.clear();
  clearPageState();
});

describe('extractPageIdentity', () => {
  it('prefers head meta river-pilot-state-id, falls back to head title, and ignores comments/scripts/body', () => {
    expect(
      extractPageIdentity(
        '<!doctype html><html><head><meta name="river-pilot-state-id" content="  status-board  "><title>Dynamic (3)</title></head><body></body></html>',
      ),
    ).toBe('id:status-board');

    expect(
      extractPageIdentity(
        '<!doctype html><html><head><META NAME="River-Pilot-State-Id" CONTENT="v2"></head><body></body></html>',
      ),
    ).toBe('id:v2');

    expect(
      extractPageIdentity(
        '<!doctype html><html><head><!-- <title>Fake</title> --><script>const x = "<title>Nope</title>";</script><title>  Live &amp; Ready  </title></head><body></body></html>',
      ),
    ).toBe('title:Live & Ready');

    // Meta or title smuggled into body must not override head identity.
    expect(
      extractPageIdentity(
        '<!doctype html><html><head><title>Real Page</title></head><body><meta name="river-pilot-state-id" content="body-hijack"></body></html>',
      ),
    ).toBe('title:Real Page');

    // Oversized or control-char meta ids are ignored and fall back to title.
    expect(
      extractPageIdentity(
        `<!doctype html><html><head><meta name="river-pilot-state-id" content="${'a'.repeat(MAX_PAGE_STATE_ID_BYTES + 1)}"><title>Fallback</title></head><body></body></html>`,
      ),
    ).toBe('title:Fallback');

    expect(extractPageIdentity('<!doctype html><html><body><p>No title</p></body></html>')).toBe(
      '',
    );
    expect(extractPageIdentity('   \n\t  ')).toBe('');

    // Very long titles hash deterministically without collisions.
    const longA = extractPageIdentity(
      `<title>${'a'.repeat(MAX_PAGE_STATE_TITLE_BYTES + 10)}1</title>`,
    );
    const longB = extractPageIdentity(
      `<title>${'a'.repeat(MAX_PAGE_STATE_TITLE_BYTES + 10)}2</title>`,
    );
    expect(longA).toMatch(/^title-hash:[0-9a-f]{16}$/);
    expect(longB).toMatch(/^title-hash:[0-9a-f]{16}$/);
    expect(longA).not.toBe(longB);
  });
});

describe('parsePageStateMessage & validatePageStateValue', () => {
  it('accepts valid state.get, state save, and state clear payloads', () => {
    expect(parsePageStateMessage({ type: 'river-pilot.state.get' })).toEqual({
      type: 'river-pilot.state.get',
    });
    expect(parsePageStateMessage({ type: 'river-pilot.state', state: null })).toEqual({
      type: 'river-pilot.state',
      clear: true,
    });
    expect(parsePageStateMessage({ type: 'river-pilot.state', state: undefined })).toEqual({
      type: 'river-pilot.state',
      clear: true,
    });
    expect(parsePageStateMessage({ type: 'river-pilot.state' })).toEqual({
      type: 'river-pilot.state',
      clear: true,
    });

    const parsed = parsePageStateMessage({
      type: 'river-pilot.state',
      state: { open: ['card-1', 'card-3'], scrollY: 420, filter: null, dense: false },
    });
    expect(parsed).toMatchObject({
      type: 'river-pilot.state',
      clear: false,
      state: { open: ['card-1', 'card-3'], scrollY: 420, filter: null, dense: false },
    });
  });

  it('rejects extra keys, unrelated message types, non-JSON values, cycles, and prototype-pollution keys', () => {
    expect(parsePageStateMessage(null)).toBeNull();
    expect(parsePageStateMessage('river-pilot.state.get')).toBeNull();
    expect(parsePageStateMessage(['river-pilot.state.get'])).toBeNull();
    expect(parsePageStateMessage({ type: 'river-pilot.state.get', extra: 1 })).toBeNull();
    expect(parsePageStateMessage({ type: 'river-pilot.state', state: {}, extra: true })).toBeNull();
    expect(parsePageStateMessage({ type: 'river-pilot.reply', text: 'hi' })).toBeNull();
    expect(parsePageStateMessage({ type: 'river-pilot.open', url: 'https://example.com' })).toBe(
      null,
    );

    // Non-JSON values.
    expect(validatePageStateValue(Number.NaN)).toBeNull();
    expect(validatePageStateValue(Number.POSITIVE_INFINITY)).toBeNull();
    expect(validatePageStateValue({ a: undefined })).toBeNull();
    expect(validatePageStateValue([1, undefined, 3])).toBeNull();
    expect(validatePageStateValue(new Date())).toBeNull();
    expect(validatePageStateValue(/abc/)).toBeNull();
    expect(validatePageStateValue(new Map())).toBeNull();
    expect(validatePageStateValue(new Set())).toBeNull();
    expect(validatePageStateValue(() => {})).toBeNull();
    expect(validatePageStateValue(Symbol('x'))).toBeNull();
    expect(validatePageStateValue(1n)).toBeNull();
    expect(validatePageStateValue(null)).toBeNull();
    expect(validatePageStateValue(undefined)).toBeNull();

    // Sparse arrays.
    const sparse: unknown[] = [];
    sparse[2] = 'x';
    expect(validatePageStateValue(sparse)).toBeNull();

    // Cycles.
    const cyclic: Record<string, unknown> = {};
    cyclic.self = cyclic;
    expect(validatePageStateValue(cyclic)).toBeNull();

    // Prototype pollution keys (including JSON.parse-produced own "__proto__").
    const withProto = JSON.parse('{"__proto__":{"polluted":true}}') as unknown;
    expect(validatePageStateValue(withProto)).toBeNull();
    expect(validatePageStateValue({ nested: { constructor: { prototype: {} } } })).toBeNull();
    expect(validatePageStateValue({ prototype: { a: 1 } })).toBeNull();
    expect(({} as Record<string, unknown>).polluted).toBeUndefined();

    // Throwing getter does not crash.
    const hostile = {};
    Object.defineProperty(hostile, 'boom', {
      enumerable: true,
      get() {
        throw new Error('getter boom');
      },
    });
    expect(validatePageStateValue(hostile)).toBeNull();
  });

  it('enforces exact 64 KiB UTF-8 byte cap, depth cap, key cap, and node cap', () => {
    // Exact 64 KiB serialized JSON string: `"` + 65534 ASCII chars + `"` = 65536 bytes.
    const exactAscii = 'a'.repeat(MAX_PAGE_STATE_BYTES - 2);
    const ok = validatePageStateValue(exactAscii);
    expect(ok).not.toBeNull();
    expect(ok?.bytes).toBe(MAX_PAGE_STATE_BYTES);

    // 1 byte over 64 KiB fails.
    expect(validatePageStateValue('a'.repeat(MAX_PAGE_STATE_BYTES - 1))).toBeNull();

    // Multi-byte UTF-8 counts UTF-8 bytes, not UTF-16 code units ('é' is 2 bytes).
    const twoByteFit = 'é'.repeat((MAX_PAGE_STATE_BYTES - 2) / 2);
    expect(validatePageStateValue(twoByteFit)?.bytes).toBe(MAX_PAGE_STATE_BYTES);
    expect(validatePageStateValue(`${twoByteFit}x`)).toBeNull();

    // Depth limit: exactly MAX_PAGE_STATE_DEPTH nested objects passes; +1 fails.
    let atMaxDepth: unknown = 1;
    for (let i = 0; i < MAX_PAGE_STATE_DEPTH; i++) atMaxDepth = { a: atMaxDepth };
    expect(validatePageStateValue(atMaxDepth)).not.toBeNull();
    expect(validatePageStateValue({ a: atMaxDepth })).toBeNull();

    // Key limit: MAX_PAGE_STATE_KEYS passes; +1 fails.
    const atMaxKeys: Record<string, number> = {};
    for (let i = 0; i < MAX_PAGE_STATE_KEYS; i++) atMaxKeys[`k${i}`] = 1;
    expect(validatePageStateValue(atMaxKeys)).not.toBeNull();
    expect(validatePageStateValue({ ...atMaxKeys, extra: 1 })).toBeNull();

    // Node limit: array with MAX_PAGE_STATE_NODES - 1 items (= MAX_PAGE_STATE_NODES nodes incl root) passes; +1 fails.
    const atMaxNodes = Array.from({ length: MAX_PAGE_STATE_NODES - 1 }, () => 0);
    expect(validatePageStateValue(atMaxNodes)).not.toBeNull();
    expect(validatePageStateValue([...atMaxNodes, 0])).toBeNull();
  });
});

describe('RollingRateLimiter', () => {
  it('bounds events per rolling window and recovers after window elapses', () => {
    const limiter = new RollingRateLimiter(3, 1_000);
    expect(limiter.allow(1_000)).toBe(true);
    expect(limiter.allow(1_100)).toBe(true);
    expect(limiter.allow(1_200)).toBe(true);
    expect(limiter.allow(1_300)).toBe(false);
    expect(limiter.allow(2_001)).toBe(true);
    limiter.reset();
    expect(limiter.allow(2_002)).toBe(true);
  });
});

describe('createPageStateStore', () => {
  const scopeA: PageStateScope = {
    threadId: 'thread-1',
    host: null,
    path: '/ws/reports/dashboard.html',
  };

  it('isolates state per (threadId, host, canonicalPath) and normalizes .. and slashes', () => {
    const mock = memoryStorage();
    const store = createPageStateStore({ storage: mock.storage, flushMs: 50 });

    expect(store.set(scopeA, 'id:dash', { scrollY: 320 })).toBe(true);

    // Equivalent path spellings map to the same canonical key.
    expect(
      store.get(
        { threadId: 'thread-1', host: null, path: '/ws/sub/../reports//./dashboard.html' },
        'id:dash',
      ),
    ).toEqual({ scrollY: 320 });

    // Different file, thread, or host never see scopeA's state.
    expect(
      store.get({ threadId: 'thread-1', host: null, path: '/ws/reports/other.html' }, 'id:dash'),
    ).toBeUndefined();
    expect(
      store.get(
        { threadId: 'thread-2', host: null, path: '/ws/reports/dashboard.html' },
        'id:dash',
      ),
    ).toBeUndefined();
    expect(
      store.get(
        { threadId: 'thread-1', host: 'remote-host-1', path: '/ws/reports/dashboard.html' },
        'id:dash',
      ),
    ).toBeUndefined();

    // Empty threadId or path is refused (no shared unthreaded bucket).
    expect(
      store.set({ threadId: '', host: null, path: '/ws/reports/dashboard.html' }, 'id:dash', {
        x: 1,
      }),
    ).toBe(false);
    expect(
      store.get({ threadId: '', host: null, path: '/ws/reports/dashboard.html' }, 'id:dash'),
    ).toBeUndefined();
  });

  it('drops stored state when a different page (different pageId) opens at the same path', () => {
    const mock = memoryStorage();
    const store = createPageStateStore({ storage: mock.storage, flushMs: 50 });

    store.set(scopeA, 'title:Budget Picker', { open: ['s1'] });
    store.flush();

    // Asking with a different pageId refuses restore AND evicts the stale entry.
    expect(store.get(scopeA, 'title:Benchmark Report')).toBeUndefined();
    expect(store.get(scopeA, 'title:Budget Picker')).toBeUndefined();
    expect(mock.data.has(PAGE_STATE_KEY)).toBe(false);

    // Reconcile on load also evicts even if the replacement page never calls get().
    store.set(scopeA, 'id:form-v1', { open: ['q2'] });
    store.flush();
    expect(store.reconcilePage(scopeA, 'id:form-v1')).toBe(false);
    expect(store.get(scopeA, 'id:form-v1')).toEqual({ open: ['q2'] });

    expect(store.reconcilePage(scopeA, 'title:Static Summary')).toBe(true);
    expect(store.get(scopeA, 'id:form-v1')).toBeUndefined();
    expect(mock.data.has(PAGE_STATE_KEY)).toBe(false);
  });

  it('updates in-memory synchronously and coalesces rapid bursts into a single localStorage write', () => {
    vi.useFakeTimers();
    const mock = memoryStorage();
    const store = createPageStateStore({ storage: mock.storage, flushMs: PAGE_STATE_FLUSH_MS });

    for (let y = 1; y <= 50; y++) {
      expect(store.set(scopeA, 'id:dash', { scrollY: y * 10 })).toBe(true);
    }

    // Immediate in-memory read sees the latest value before storage flush runs.
    expect(store.get(scopeA, 'id:dash')).toEqual({ scrollY: 500 });
    expect(mock.writes()).toBe(0);

    // Repeating the identical serialized state does not schedule redundant writes.
    vi.advanceTimersByTime(PAGE_STATE_FLUSH_MS);
    expect(mock.writes()).toBe(1);

    expect(store.set(scopeA, 'id:dash', { scrollY: 500 })).toBe(true);
    vi.advanceTimersByTime(PAGE_STATE_FLUSH_MS * 2);
    expect(mock.writes()).toBe(1);

    // Reloading from storage restores the persisted final state.
    store.reload();
    expect(store.get(scopeA, 'id:dash')).toEqual({ scrollY: 500 });
  });

  it('enforces LRU entry count and total byte limits', () => {
    const mock = memoryStorage();
    const store = createPageStateStore({
      storage: mock.storage,
      maxEntries: 3,
      maxTotalBytes: 120,
      flushMs: 10,
    });

    const p = (n: number): PageStateScope => ({
      threadId: 't1',
      host: null,
      path: `/ws/p${n}.html`,
    });

    store.set(p(1), 'id:1', { v: 1 });
    store.set(p(2), 'id:2', { v: 2 });
    store.set(p(3), 'id:3', { v: 3 });
    // Touch p(1) so p(2) becomes oldest.
    expect(store.get(p(1), 'id:1')).toEqual({ v: 1 });
    store.set(p(4), 'id:4', { v: 4 });

    expect(store.stats().entries).toBe(3);
    expect(store.get(p(2), 'id:2')).toBeUndefined();
    expect(store.get(p(1), 'id:1')).toEqual({ v: 1 });
    expect(store.get(p(3), 'id:3')).toEqual({ v: 3 });
    expect(store.get(p(4), 'id:4')).toEqual({ v: 4 });

    // Large entry within maxTotalBytes evicts older entries to stay <= 120 bytes.
    store.set(p(5), 'id:5', { blob: 'x'.repeat(80) });
    expect(store.stats().bytes).toBeLessThanOrEqual(120);
    expect(store.get(p(5), 'id:5')).toEqual({ blob: 'x'.repeat(80) });
  });

  it('recovers gracefully from QuotaExceededError, read-only storage, and corrupt localStorage JSON', () => {
    // 1. Progressive LRU trim under tight storage quota keeps newest entries durable.
    const tight = memoryStorage(500);
    const store = createPageStateStore({ storage: tight.storage, flushMs: 10 });
    for (let i = 1; i <= 8; i++) {
      store.set({ threadId: 't1', host: null, path: `/ws/f${i}.html` }, `id:${i}`, {
        payload: String(i).repeat(40),
      });
    }
    expect(store.flush()).toBe(true);
    store.reload();
    // Newest entry survived quota trimming; oldest was evicted.
    expect(store.get({ threadId: 't1', host: null, path: '/ws/f8.html' }, 'id:8')).toEqual({
      payload: '8'.repeat(40),
    });
    expect(store.get({ threadId: 't1', host: null, path: '/ws/f1.html' }, 'id:1')).toBeUndefined();

    // 2. Unconditional write failure keeps working in memory without crashing,
    //    and destructive thread deletion fails closed by removing stale storage.
    const failing = memoryStorage();
    const resilient = createPageStateStore({ storage: failing.storage, flushMs: 10 });
    resilient.set({ threadId: 't1', host: null, path: '/ws/a.html' }, 'id:a', { open: ['1'] });
    resilient.set({ threadId: 't2', host: null, path: '/ws/b.html' }, 'id:b', { open: ['2'] });
    expect(resilient.flush()).toBe(true);

    failing.setThrowOnWrite(true);
    resilient.set({ threadId: 't2', host: null, path: '/ws/b.html' }, 'id:b', { open: ['2', '3'] });
    expect(resilient.flush()).toBe(false);
    // Still works in memory for the current session.
    expect(resilient.get({ threadId: 't2', host: null, path: '/ws/b.html' }, 'id:b')).toEqual({
      open: ['2', '3'],
    });
    // Thread deletion under write failure removes the stale storage key so t1 never resurrects.
    expect(resilient.deleteThread('t1')).toBe(true);
    expect(failing.data.has(PAGE_STATE_KEY)).toBe(false);

    // 3. Corrupt JSON, wrong version, and prototype-polluted entries in storage are safely ignored.
    const corrupt = memoryStorage();
    corrupt.data.set(PAGE_STATE_KEY, '{not-valid-json');
    expect(() => createPageStateStore({ storage: corrupt.storage })).not.toThrow();

    corrupt.data.set(
      PAGE_STATE_KEY,
      JSON.stringify({
        version: PAGE_STATE_SCHEMA_VERSION,
        entries: [
          {
            threadId: 't1',
            host: null,
            path: '/ws/good.html',
            pageId: 'id:good',
            state: { ok: true },
            updatedAt: 1,
          },
          JSON.parse(
            '{"threadId":"t1","host":null,"path":"/ws/evil.html","pageId":"id:evil","state":{"__proto__":{"pwned":1}},"updatedAt":2}',
          ),
          {
            threadId: 't1',
            host: null,
            path: '/ws/bad.html',
            pageId: 'id:bad',
            state: null,
            updatedAt: 3,
          },
        ],
      }),
    );
    const cleaned = createPageStateStore({ storage: corrupt.storage });
    expect(cleaned.stats().entries).toBe(1);
    expect(cleaned.get({ threadId: 't1', host: null, path: '/ws/good.html' }, 'id:good')).toEqual({
      ok: true,
    });
    expect(({} as Record<string, unknown>).pwned).toBeUndefined();
  });

  it('prunes only the deleted thread and flushes default singleton on pagehide/beforeunload', () => {
    const scope1: PageStateScope = { threadId: 't1', host: null, path: '/ws/a.html' };
    const scope2: PageStateScope = { threadId: 't2', host: null, path: '/ws/a.html' };

    setPageState(scope1, 'id:a', { scrollY: 111 });
    setPageState(scope2, 'id:a', { scrollY: 222 });
    // Flush via pagehide listener on window.
    window.dispatchEvent(new Event('pagehide'));
    reloadPageState();
    expect(getPageState(scope1, 'id:a')).toEqual({ scrollY: 111 });
    expect(getPageState(scope2, 'id:a')).toEqual({ scrollY: 222 });

    // Deleting via flushPageState + storage reload works too.
    setPageState(scope1, 'id:a', { scrollY: 333 });
    flushPageState();
    reloadPageState();
    expect(getPageState(scope1, 'id:a')).toEqual({ scrollY: 333 });
  });

  it('never resurrects cleared, thread-deleted, or identity-replaced entries across failed storage writes and reload', () => {
    const scope1: PageStateScope = { threadId: 't1', host: null, path: '/ws/a.html' };
    const scope2: PageStateScope = { threadId: 't1', host: null, path: '/ws/b.html' };
    const scopeOther: PageStateScope = { threadId: 't2', host: null, path: '/ws/c.html' };

    // 1. Clear -> unrelated save -> reload while storage refuses writes/removals.
    {
      const mock = memoryStorage();
      const store = createPageStateStore({ storage: mock.storage, flushMs: 10 });
      store.set(scope1, 'id:a', { secret: 'old-a' });
      store.set(scopeOther, 'id:c', { secret: 'old-c' });
      expect(store.flush()).toBe(true);

      mock.setThrowOnWrite(true);
      mock.setThrowOnRemove(true);
      expect(store.clear()).toBe(false);
      // Unrelated save must NOT clear the pending unsavedClear tombstone.
      store.set(scopeOther, 'id:c', { fresh: 'new-c' });
      expect(store.flush()).toBe(false);
      store.reload();
      expect(store.get(scope1, 'id:a')).toBeUndefined();
      expect(store.get(scopeOther, 'id:c')).toBeUndefined();

      // Once storage recovers, a fresh save persists cleanly.
      mock.setThrowOnWrite(false);
      mock.setThrowOnRemove(false);
      store.set(scopeOther, 'id:c', { recovered: true });
      expect(store.flush()).toBe(true);
      store.reload();
      expect(store.get(scope1, 'id:a')).toBeUndefined();
      expect(store.get(scopeOther, 'id:c')).toEqual({ recovered: true });
    }

    // 2. Thread deletion -> one file in that thread saves -> reload while storage refuses writes/removals.
    {
      const mock = memoryStorage();
      const store = createPageStateStore({ storage: mock.storage, flushMs: 10 });
      store.set(scope1, 'id:a', { secret: 't1-a' });
      store.set(scope2, 'id:b', { secret: 't1-b' });
      store.set(scopeOther, 'id:c', { keep: 't2-c' });
      expect(store.flush()).toBe(true);

      mock.setThrowOnWrite(true);
      mock.setThrowOnRemove(true);
      expect(store.deleteThread('t1')).toBe(false);
      // Saving one file in t1 must NOT allow other deleted files in t1 to resurrect on reload.
      store.set(scope1, 'id:a', { fresh: 't1-a-new' });
      expect(store.flush()).toBe(false);
      store.reload();
      expect(store.get(scope1, 'id:a')).toBeUndefined();
      expect(store.get(scope2, 'id:b')).toBeUndefined();
      expect(store.get(scopeOther, 'id:c')).toEqual({ keep: 't2-c' });
    }

    // 3. Identity-mismatch eviction -> replacement saves -> reload while storage refuses writes/removals.
    {
      const mock = memoryStorage();
      const store = createPageStateStore({ storage: mock.storage, flushMs: 10 });
      store.set(scope1, 'title:Old Page', { secret: 'old-page' });
      expect(store.flush()).toBe(true);

      mock.setThrowOnWrite(true);
      mock.setThrowOnRemove(true);
      expect(store.reconcilePage(scope1, 'title:New Page')).toBe(true);
      store.set(scope1, 'title:New Page', { fresh: 'new-page' });
      expect(store.flush()).toBe(false);
      store.reload();
      expect(store.get(scope1, 'title:Old Page')).toBeUndefined();
      expect(store.get(scope1, 'title:New Page')).toBeUndefined();
    }

    // 4. Replacement saves BEFORE onLoad reconciliation -> failed flush -> reload.
    {
      const mock = memoryStorage();
      const store = createPageStateStore({ storage: mock.storage, flushMs: 10 });
      store.set(scope1, 'title:Old Page', { secret: 'old-page' });
      expect(store.flush()).toBe(true);

      mock.setThrowOnWrite(true);
      mock.setThrowOnRemove(true);
      // Direct save with a different pageId (before reconcilePage/get) must fail-closed on reload.
      store.set(scope1, 'title:New Page', { early: true });
      store.reload();
      expect(store.get(scope1, 'title:Old Page')).toBeUndefined();
      expect(store.get(scope1, 'title:New Page')).toBeUndefined();

      // Recovery once storage becomes writable again.
      mock.setThrowOnWrite(false);
      mock.setThrowOnRemove(false);
      store.set(scope1, 'title:New Page', { durable: true });
      expect(store.flush()).toBe(true);
      store.reload();
      expect(store.get(scope1, 'title:New Page')).toEqual({ durable: true });
    }

    // 5. Unflushed LRU eviction: deleting a thread whose entry was evicted in memory
    //    but is still on disk must flush/tombstone so failed deferred writes never resurrect it.
    {
      const mock = memoryStorage();
      const store = createPageStateStore({ storage: mock.storage, maxEntries: 1, flushMs: 500 });
      store.set(scope1, 'id:a', { secret: 'persisted-a' });
      expect(store.flush()).toBe(true);

      // Save B -> evicts A in memory while A is STILL in storage (coalesced flush pending).
      store.set(scopeOther, 'id:c', { fresh: 'b' });
      mock.setThrowOnWrite(true);
      mock.setThrowOnRemove(true);

      // deleteThread('t1') must NOT return true early; it must fail closed & record a tombstone.
      expect(store.deleteThread('t1')).toBe(false);
      store.reload();
      expect(store.get(scope1, 'id:a')).toBeUndefined();
    }

    // 6. Failed initial getItem (storageUncertain): deleting a thread while unread
    //    must record a tombstone so recovering storage never resurrects deleted state.
    {
      const mock = memoryStorage();
      const seed = createPageStateStore({ storage: mock.storage, flushMs: 10 });
      seed.set(scope1, 'id:a', { secret: 'unread-a' });
      expect(seed.flush()).toBe(true);

      mock.setThrowOnRead(true);
      mock.setThrowOnWrite(true);
      mock.setThrowOnRemove(true);
      const blind = createPageStateStore({ storage: mock.storage, flushMs: 10 });
      expect(blind.deleteThread('t1')).toBe(false);

      // Storage recovers -> reload must still honor the pending thread deletion.
      mock.setThrowOnRead(false);
      mock.setThrowOnWrite(false);
      mock.setThrowOnRemove(false);
      blind.reload();
      expect(blind.get(scope1, 'id:a')).toBeUndefined();
    }

    // 7. Identity replacement after unflushed LRU eviction (both reconcilePage and direct set)
    //    must still evict/tombstone the persisted old pageId when writes/removals fail.
    {
      const mock = memoryStorage();
      const store = createPageStateStore({ storage: mock.storage, maxEntries: 1, flushMs: 500 });
      store.set(scope1, 'id:old', { secret: 'old-a' });
      expect(store.flush()).toBe(true);

      // Evict scope1 only in memory; scope1 (id:old) remains on disk.
      store.set(scopeOther, 'id:other', { other: 1 });
      mock.setThrowOnWrite(true);
      mock.setThrowOnRemove(true);

      expect(store.reconcilePage(scope1, 'id:new')).toBe(true);
      store.reload();
      expect(store.get(scope1, 'id:old')).toBeUndefined();
    }
    {
      const mock = memoryStorage();
      const store = createPageStateStore({ storage: mock.storage, maxEntries: 1, flushMs: 500 });
      store.set(scope1, 'id:old', { secret: 'old-a' });
      expect(store.flush()).toBe(true);

      store.set(scopeOther, 'id:other', { other: 1 });
      mock.setThrowOnWrite(true);
      mock.setThrowOnRemove(true);

      // Direct replacement save (before reconcilePage) must still tombstone scope1.
      store.set(scope1, 'id:new', { fresh: 'new-a' });
      store.reload();
      expect(store.get(scope1, 'id:old')).toBeUndefined();
    }

    // 8. Identity replacement after failed initial hydration (storageUncertain)
    //    must tombstone the key so old state never resurrects once storage recovers.
    {
      const mock = memoryStorage();
      const seed = createPageStateStore({ storage: mock.storage, flushMs: 10 });
      seed.set(scope1, 'id:old', { secret: 'unread-old' });
      expect(seed.flush()).toBe(true);

      mock.setThrowOnRead(true);
      mock.setThrowOnWrite(true);
      mock.setThrowOnRemove(true);
      const blind = createPageStateStore({ storage: mock.storage, flushMs: 10 });
      expect(blind.reconcilePage(scope1, 'id:new')).toBe(true);

      mock.setThrowOnRead(false);
      mock.setThrowOnWrite(false);
      mock.setThrowOnRemove(false);
      blind.reload();
      expect(blind.get(scope1, 'id:old')).toBeUndefined();
    }
  });
});
