// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  briefIdFromPagePath,
  briefPagePath,
  canonicalPagePath,
  clearPageGrants,
  createPageGrantStore,
  decidePage,
  formatExplainReply,
  GESTURE_GRANT_MS,
  GESTURE_REPORT_WAIT_MS,
  GestureGate,
  isBriefPagePath,
  lapsePageReplies,
  MAX_PAGE_REPLIES_PER_MINUTE,
  MAX_PAGE_REPLY_DATA_BYTES,
  MAX_PAGE_REPLY_DATA_DEPTH,
  MAX_PAGE_REPLY_TEXT_CHARS,
  PAGE_GRANTS_KEY,
  PAGE_GRANTS_SCHEMA_VERSION,
  pageDecision,
  pageEpoch,
  pageGrantsVersion,
  PageRateLimiter,
  parsePageMessage,
  previewDocumentPath,
  reloadPageGrants,
  revokePage,
  revokeThreadPageGrants,
  subscribePageGrants,
  type GrantStorage,
  type PageGrant,
} from '../src/pageBridge';

it('accepts valid river-pilot.reply and river-pilot.open payloads and rejects malformed or oversized ones', () => {
  expect(parsePageMessage({ type: 'river-pilot.reply', text: '  Use SQLite  ' })).toEqual({
    type: 'river-pilot.reply',
    text: 'Use SQLite',
  });
  expect(
    parsePageMessage({
      type: 'river-pilot.reply',
      text: 'Choose A',
      data: { q1: 'A', flags: [true, 2] },
    }),
  ).toEqual({
    type: 'river-pilot.reply',
    text: 'Choose A',
    data: { q1: 'A', flags: [true, 2] },
  });
  expect(parsePageMessage({ type: 'river-pilot.open', url: 'https://example.com/docs' })).toEqual({
    type: 'river-pilot.open',
    url: 'https://example.com/docs',
  });

  // Extra keys, blank text, unknown types, non-plain objects, oversized text/data, deep nesting.
  expect(parsePageMessage({ type: 'river-pilot.reply', text: 'ok', extra: 1 })).toBeNull();
  expect(parsePageMessage({ type: 'river-pilot.reply', text: '   ' })).toBeNull();
  expect(parsePageMessage({ type: 'river-pilot.unknown', text: 'ok' })).toBeNull();
  expect(parsePageMessage(['river-pilot.reply'])).toBeNull();
  expect(parsePageMessage(null)).toBeNull();
  expect(
    parsePageMessage({
      type: 'river-pilot.reply',
      text: 'x'.repeat(MAX_PAGE_REPLY_TEXT_CHARS + 1),
    }),
  ).toBeNull();
  expect(
    parsePageMessage({
      type: 'river-pilot.reply',
      text: 'ok',
      data: { blob: 'a'.repeat(MAX_PAGE_REPLY_DATA_BYTES) },
    }),
  ).toBeNull();

  let nested: unknown = 'leaf';
  for (let i = 0; i <= MAX_PAGE_REPLY_DATA_DEPTH; i++) nested = { next: nested };
  expect(parsePageMessage({ type: 'river-pilot.reply', text: 'ok', data: nested })).toBeNull();
  expect(parsePageMessage({ type: 'river-pilot.open', url: '' })).toBeNull();
  expect(parsePageMessage({ type: 'river-pilot.open', url: 'https://a.com', extra: 1 })).toBeNull();
});

it('rate-limits confirmed sends per document to 5 per rolling minute', () => {
  const limiter = new PageRateLimiter();
  const base = 1_000_000;
  for (let i = 0; i < MAX_PAGE_REPLIES_PER_MINUTE; i++) {
    expect(limiter.canSend('local:quiz.html', base + i * 1000)).toBe(true);
    expect(limiter.record('local:quiz.html', base + i * 1000)).toBe(true);
  }
  expect(limiter.canSend('local:quiz.html', base + 10_000)).toBe(false);
  expect(limiter.record('local:quiz.html', base + 10_000)).toBe(false);
  // Until the oldest send leaves the window, `retryAt` names when it does.
  expect(limiter.retryAt('local:quiz.html', base + 10_000)).toBe(base + 60_000);
  // Another document has its own independent bucket.
  expect(limiter.canSend('local:other.html', base + 10_000)).toBe(true);
  expect(limiter.retryAt('local:other.html', base + 10_000)).toBe(0);
  // Once the oldest timestamp rolls past 60s, a slot opens up.
  expect(limiter.canSend('local:quiz.html', base + 61_000)).toBe(true);
  expect(limiter.retryAt('local:quiz.html', base + 61_000)).toBe(0);
});

describe('GestureGate', () => {
  it('takes one message per gesture, whichever of the two arrives first', () => {
    const gate = new GestureGate<string>();
    // The report first: the click's first message takes it, its second finds none.
    expect(gate.gesture(1_000, 1_010)).toBeNull();
    expect(gate.message('first', 1_012)).toBe('first');
    expect(gate.message('second of the click', 1_013)).toBeNull();
    // A later click never lends its gesture to that second message.
    expect(gate.gesture(1_400, 1_410)).toBeNull();
    expect(gate.message('next click', 1_402)).toBe('next click');

    // The messages first: the report takes the first; the rest of that click never pairs.
    const raced = new GestureGate<string>();
    expect(raced.message('A', 2_005)).toBeNull();
    expect(raced.message('B, same click', 2_006)).toBeNull();
    expect(raced.gesture(2_000, 2_020)).toBe('A');
    expect(raced.gesture(2_300, 2_310)).toBeNull();
    expect(raced.message('own message of the later click', 2_305)).toBe(
      'own message of the later click',
    );
  });

  it('takes a quick second click, but never a message from before a gesture', () => {
    const gate = new GestureGate<string>();
    expect(gate.gesture(1_000, 1_004)).toBeNull();
    expect(gate.message('first click', 1_005)).toBe('first click');
    // The second click's message beats its report by IPC, 200 ms on.
    expect(gate.message('second click', 1_205)).toBeNull();
    expect(gate.gesture(1_200, 1_225)).toBe('second click');

    // A timer's message, or one posted in the background, precedes the next click.
    expect(gate.message('timer after the click', 1_260)).toBeNull();
    expect(gate.gesture(1_500, 1_510)).toBeNull();
    expect(gate.message('third click', 1_505)).toBe('third click');
  });

  it('lets a gesture or a waiting message expire, and forgets both on reset', () => {
    const gate = new GestureGate<string>();
    expect(gate.gesture(1_000, 1_005)).toBeNull();
    expect(gate.message('too late', 1_000 + GESTURE_GRANT_MS + 1)).toBeNull();

    const waits = new GestureGate<string>();
    expect(waits.message('waited too long', 5_000)).toBeNull();
    expect(waits.gesture(4_990, 5_000 + GESTURE_REPORT_WAIT_MS + 1)).toBeNull();
    // A report older than the grant is no gesture at all.
    expect(waits.gesture(6_000, 6_000 + GESTURE_GRANT_MS + 1)).toBeNull();
    expect(waits.message('after a stale report', 6_000 + GESTURE_GRANT_MS + 2)).toBeNull();

    const reset = new GestureGate<string>();
    expect(reset.gesture(9_000, 9_001)).toBeNull();
    reset.reset(9_001);
    expect(reset.message('after reset', 9_002)).toBeNull();
    expect(reset.message('held', 9_100)).toBeNull();
    reset.reset(9_101);
    expect(reset.gesture(9_095, 9_110)).toBeNull();
  });

  it('refuses a gesture from before a reset whose report arrives after it', () => {
    const gate = new GestureGate<string>();
    // A gesture at 1000; replies go off at 1005 and on again at 1010; its report lands at 1020.
    gate.reset(1_005);
    gate.reset(1_010);
    expect(gate.gesture(1_000, 1_020)).toBeNull();
    expect(gate.message('no gesture of its own', 1_021)).toBeNull();
    // A waiting message is refused the stale report too.
    const waiting = new GestureGate<string>();
    waiting.reset(2_005);
    expect(waiting.message('after the reset', 2_008)).toBeNull();
    expect(waiting.gesture(2_000, 2_020)).toBeNull();
    // A gesture after the reset still counts.
    expect(waiting.gesture(2_006, 2_022)).toBe('after the reset');
  });

  it('keeps a second click waiting while the first click takes its report', () => {
    const gate = new GestureGate<string>();
    expect(gate.message('first', 1_005)).toBeNull();
    expect(gate.message('second', 1_205)).toBeNull();
    expect(gate.gesture(1_000, 1_220)).toBe('first');
    expect(gate.gesture(1_200, 1_225)).toBe('second');
  });
});

describe('canonicalPagePath', () => {
  it('normalizes redundant slashes, dot segments, and trailing slashes while preserving remote prefixes', () => {
    expect(canonicalPagePath('/ws/quiz.html')).toBe('/ws/quiz.html');
    expect(canonicalPagePath('/ws//sub/./a/../quiz.html')).toBe('/ws/sub/quiz.html');
    expect(canonicalPagePath('/ws/quiz.html/')).toBe('/ws/quiz.html');
    expect(canonicalPagePath('/../../ws/quiz.html')).toBe('/ws/quiz.html');
    expect(canonicalPagePath('/')).toBe('/');
    expect(canonicalPagePath('reports/./sub/../quiz.html')).toBe('reports/quiz.html');
    expect(canonicalPagePath('../quiz.html')).toBe('../quiz.html');
    expect(canonicalPagePath('box:/ws//a/../quiz.html')).toBe('box:/ws/quiz.html');
    expect(canonicalPagePath('/ws/report\\images/quiz.html')).toBe('/ws/report\\images/quiz.html');
    expect(canonicalPagePath('box:/ws/report\\images/quiz.html')).toBe(
      'box:/ws/report\\images/quiz.html',
    );
    expect(canonicalPagePath('')).toBe('');
  });

  it('normalizes Windows drive, UNC, and extended-length paths consistently', () => {
    expect(canonicalPagePath('C:\\work\\quiz.html')).toBe('C:/work/quiz.html');
    expect(canonicalPagePath('c:/work//sub/../quiz.html')).toBe('C:/work/quiz.html');
    expect(canonicalPagePath(previewDocumentPath('quiz.html', 'C:\\work\\'))).toBe(
      'C:/work/quiz.html',
    );
    expect(canonicalPagePath('C:\\work\\..\\..\\quiz.html')).toBe('C:/quiz.html');
    expect(canonicalPagePath('\\\\server\\share\\dir\\..\\quiz.html')).toBe(
      '\\\\server\\share\\quiz.html',
    );
    expect(canonicalPagePath('\\\\server\\share/dir/quiz.html')).toBe(
      '\\\\server\\share\\dir\\quiz.html',
    );
    expect(canonicalPagePath('\\\\server\\share\\..\\..\\quiz.html')).toBe(
      '\\\\server\\share\\quiz.html',
    );
    expect(canonicalPagePath('\\\\?\\c:\\work\\sub\\..\\quiz.html')).toBe(
      '\\\\?\\C:\\work\\quiz.html',
    );
    expect(canonicalPagePath('\\\\?\\unc\\server\\share\\dir\\..\\quiz.html')).toBe(
      '\\\\?\\UNC\\server\\share\\quiz.html',
    );
  });

  it('preserves synthetic brief:<id> identities distinct from POSIX, Windows, and remote workspace paths', () => {
    const id = 'dd8d365c-02f1-40bb-a3d6-a05ca557546c';
    const briefPath = briefPagePath(id);
    expect(briefPath).toBe(`brief:${id}`);
    expect(isBriefPagePath(briefPath)).toBe(true);
    expect(canonicalPagePath(briefPath)).toBe(briefPath);

    // Path-separator characters in an ID are percent-encoded so they cannot traverse or collide.
    const tricky = briefPagePath('../etc/passwd');
    expect(isBriefPagePath(tricky)).toBe(true);
    expect(canonicalPagePath(tricky)).toBe(tricky);
    expect(tricky).not.toContain('/');

    // Workspace files (even one literally named `brief:<id>` or on a remote host named `brief`)
    // never normalize to or match a synthetic brief identity.
    const localFile = canonicalPagePath(previewDocumentPath(briefPath, '/ws'));
    expect(localFile).toBe(`/ws/${briefPath}`);
    expect(isBriefPagePath(localFile)).toBe(false);
    expect(localFile).not.toBe(briefPath);

    const remoteHostBrief = canonicalPagePath('brief:/ws/report.html');
    expect(remoteHostBrief).toBe('brief:/ws/report.html');
    expect(isBriefPagePath(remoteHostBrief)).toBe(false);
    expect(remoteHostBrief).not.toBe(briefPath);

    expect(briefPagePath('   ')).toBe('');
    expect(isBriefPagePath('brief:')).toBe(false);
    expect(briefIdFromPagePath(briefPath)).toBe(id);
    expect(briefIdFromPagePath(tricky)).toBe('../etc/passwd');
    expect(briefIdFromPagePath(localFile)).toBeUndefined();
    expect(briefIdFromPagePath(remoteHostBrief)).toBeUndefined();
  });
});

describe('parsePageMessage brief actions (send/ignore/explain) and formatExplainReply', () => {
  it('validates optional action on river-pilot.reply and river-pilot.explain payloads', () => {
    expect(
      parsePageMessage({
        type: 'river-pilot.reply',
        action: 'ignore',
        text: 'Ignored: Which schedule?',
        data: { action: 'ignore', skipped: true },
      }),
    ).toEqual({
      type: 'river-pilot.reply',
      action: 'ignore',
      text: 'Ignored: Which schedule?',
      data: { action: 'ignore', skipped: true },
    });

    expect(
      parsePageMessage({
        type: 'river-pilot.reply',
        action: 'send',
        text: 'Approve Option A',
        nonce: 'rp:card-1:1',
      }),
    ).toEqual({
      type: 'river-pilot.reply',
      action: 'send',
      text: 'Approve Option A',
      nonce: 'rp:card-1:1',
    });

    expect(
      parsePageMessage({
        type: 'river-pilot.reply',
        text: 'Bad nonce',
        nonce: 'n'.repeat(65),
      }),
    ).toBeNull();

    expect(
      parsePageMessage({
        type: 'river-pilot.reply',
        action: 'invalid',
        text: 'Nope',
      }),
    ).toBeNull();

    expect(
      parsePageMessage({
        type: 'river-pilot.explain',
        questions: ['  Which schedule?  ', 'Which checks?'],
        text: 'Need rollout tradeoffs',
        nonce: 'rp:card-1:2',
      }),
    ).toEqual({
      type: 'river-pilot.explain',
      questions: ['Which schedule?', 'Which checks?'],
      text: 'Need rollout tradeoffs',
      nonce: 'rp:card-1:2',
    });

    expect(parsePageMessage({ type: 'river-pilot.explain', questions: [] })).toBeNull();
    expect(parsePageMessage({ type: 'river-pilot.explain', questions: ['   '] })).toBeNull();
    expect(
      parsePageMessage({ type: 'river-pilot.explain', questions: ['q'], extra: 1 }),
    ).toBeNull();
    expect(
      parsePageMessage({
        type: 'river-pilot.explain',
        questions: ['x'.repeat(501)],
      }),
    ).toBeNull();
    expect(
      parsePageMessage({
        type: 'river-pilot.explain',
        questions: Array.from({ length: 25 }, (_, i) => `Q${i}`),
      }),
    ).toBeNull();
  });

  it('formats single and multi-question explain replies within PageReply limits', () => {
    const single = formatExplainReply('Rollout Brief', ['Which schedule?']);
    expect(single.text).toContain('this question');
    expect(single.text).toContain('Rollout Brief');
    expect(single.text).toContain('> Which schedule?');
    expect(single.data).toEqual({ action: 'explain', questions: ['Which schedule?'] });

    const multi = formatExplainReply(
      'Rollout Brief',
      Array.from({ length: 12 }, (_, i) => `Q${i + 1}: ${'x'.repeat(250)}`),
    );
    expect(multi.text).toContain('these questions');
    expect([...multi.text].length).toBeLessThanOrEqual(MAX_PAGE_REPLY_TEXT_CHARS);
    expect(JSON.stringify(multi.data).length).toBeLessThanOrEqual(MAX_PAGE_REPLY_DATA_BYTES);

    // 17 ASCII prompts of 475 chars plus card metadata must still fit within 8 KiB.
    const boundary = formatExplainReply(
      'Rollout Brief',
      Array.from({ length: 17 }, (_, i) => `Q${String(i + 1).padStart(2, '0')}:${'x'.repeat(471)}`),
      undefined,
      { cardId: 'long-brief-decision-card-id', cardFp: '0123456789abcdef' },
    );
    expect(new TextEncoder().encode(JSON.stringify(boundary.data)).length).toBeLessThanOrEqual(
      MAX_PAGE_REPLY_DATA_BYTES,
    );
    expect(boundary.data.cardId).toBe('long-brief-decision-card-id');
    expect(boundary.data.cardFp).toBe('0123456789abcdef');
    expect(boundary.data.questions.length).toBeGreaterThan(0);
    expect(boundary.data.questions.length).toBeLessThan(17);
  });
});

function memoryStorage(initial: Record<string, string> = {}): GrantStorage & {
  data: Map<string, string>;
} {
  const data = new Map<string, string>(Object.entries(initial));
  return {
    data,
    getItem: (key) => data.get(key) ?? null,
    setItem: (key, value) => {
      data.set(key, value);
    },
    removeItem: (key) => {
      data.delete(key);
    },
  };
}

describe('page grants', () => {
  const grant = (overrides: Partial<PageGrant> = {}): PageGrant => ({
    threadId: 'thread-A',
    host: null,
    path: '/ws/quiz.html',
    ...overrides,
  });

  beforeEach(() => {
    localStorage.clear();
    clearPageGrants();
  });

  it('keys grants by (threadId, host, canonicalPath) so threads, hosts, and paths stay isolated', () => {
    expect(pageDecision(grant())).toBeUndefined();
    decidePage(grant(), 'always');
    expect(pageDecision(grant())).toBe('always');
    // Equivalent path spellings map to the same canonical grant.
    expect(pageDecision(grant({ path: '/ws//sub/../quiz.html' }))).toBe('always');
    expect(pageDecision(grant({ path: '/ws/./quiz.html' }))).toBe('always');
    // Different threads, hosts, or paths remain independent.
    expect(pageDecision(grant({ threadId: 'thread-B' }))).toBeUndefined();
    expect(pageDecision(grant({ path: '/ws/other.html' }))).toBeUndefined();
    expect(pageDecision(grant({ host: 'peer-1' }))).toBeUndefined();

    // Local (null) and remote ('vm-dev') with the same path and thread coexist independently.
    decidePage(grant({ host: 'vm-dev' }), 'never');
    expect(pageDecision(grant({ host: null }))).toBe('always');
    expect(pageDecision(grant({ host: 'vm-dev' }))).toBe('never');
    expect(pageDecision(grant({ host: '' }))).toBe('always');
  });

  it('persists Always and Never in versioned localStorage JSON and restores on fresh hydration', () => {
    const storage = memoryStorage();
    let clock = 1_700_000_000_000;
    const store1 = createPageGrantStore({ storage, now: () => ++clock });
    store1.decide(grant(), 'always');
    store1.decide(
      grant({ threadId: 'thread-B', host: 'vm-dev', path: '/srv//dash.html' }),
      'never',
    );

    const raw = storage.getItem(PAGE_GRANTS_KEY);
    expect(raw).not.toBeNull();
    expect(JSON.parse(raw!)).toEqual({
      version: PAGE_GRANTS_SCHEMA_VERSION,
      grants: [
        {
          threadId: 'thread-A',
          host: null,
          path: '/ws/quiz.html',
          decision: 'always',
          updatedAt: 1_700_000_000_001,
        },
        {
          threadId: 'thread-B',
          host: 'vm-dev',
          path: '/srv/dash.html',
          decision: 'never',
          updatedAt: 1_700_000_000_002,
        },
      ],
    });

    // Fresh store over the same storage simulates an app restart.
    const store2 = createPageGrantStore({ storage });
    expect(store2.decision(grant())).toBe('always');
    expect(
      store2.decision(grant({ threadId: 'thread-B', host: 'vm-dev', path: '/srv/dash.html' })),
    ).toBe('never');
    expect(
      store2.decision(grant({ threadId: 'thread-B', host: null, path: '/srv/dash.html' })),
    ).toBeUndefined();

    // Explicit revoke persists removal immediately; removing the last grant cleans up the key.
    store2.revoke(grant());
    const store3 = createPageGrantStore({ storage });
    expect(store3.decision(grant())).toBeUndefined();
    expect(
      store3.decision(grant({ threadId: 'thread-B', host: 'vm-dev', path: '/srv/dash.html' })),
    ).toBe('never');
    store3.revoke(grant({ threadId: 'thread-B', host: 'vm-dev', path: '/srv/dash.html' }));
    expect(storage.getItem(PAGE_GRANTS_KEY)).toBeNull();
  });

  it('prunes all grants for a permanently deleted thread and leaves other threads intact', () => {
    decidePage(grant({ threadId: 'thread-A', host: null, path: '/ws/a.html' }), 'always');
    decidePage(grant({ threadId: 'thread-A', host: 'vm-dev', path: '/srv/b.html' }), 'never');
    decidePage(grant({ threadId: 'thread-B', host: null, path: '/ws/a.html' }), 'always');

    const heard = vi.fn();
    const stop = subscribePageGrants(heard);
    // Deleting a thread with no grants is a no-op (no notification or write).
    revokeThreadPageGrants('thread-unknown');
    expect(heard).not.toHaveBeenCalled();

    revokeThreadPageGrants('thread-A');
    expect(heard).toHaveBeenCalledTimes(1);
    stop();

    expect(
      pageDecision(grant({ threadId: 'thread-A', host: null, path: '/ws/a.html' })),
    ).toBeUndefined();
    expect(
      pageDecision(grant({ threadId: 'thread-A', host: 'vm-dev', path: '/srv/b.html' })),
    ).toBeUndefined();
    expect(pageDecision(grant({ threadId: 'thread-B', host: null, path: '/ws/a.html' }))).toBe(
      'always',
    );

    // Deletion is persisted across reload.
    reloadPageGrants();
    expect(
      pageDecision(grant({ threadId: 'thread-A', host: null, path: '/ws/a.html' })),
    ).toBeUndefined();
    expect(pageDecision(grant({ threadId: 'thread-B', host: null, path: '/ws/a.html' }))).toBe(
      'always',
    );
  });

  it('caps stored entries with LRU eviction and refreshes recency on reads', () => {
    const storage = memoryStorage();
    const store = createPageGrantStore({ storage, maxEntries: 3 });
    store.decide(grant({ path: '/ws/1.html' }), 'always');
    store.decide(grant({ path: '/ws/2.html' }), 'always');
    store.decide(grant({ path: '/ws/3.html' }), 'always');
    // Touch 1.html so 2.html becomes the least recently used entry.
    expect(store.decision(grant({ path: '/ws/1.html' }))).toBe('always');
    store.decide(grant({ path: '/ws/4.html' }), 'never');

    expect(store.size()).toBe(3);
    expect(store.decision(grant({ path: '/ws/2.html' }))).toBeUndefined();
    expect(store.decision(grant({ path: '/ws/1.html' }))).toBe('always');
    expect(store.decision(grant({ path: '/ws/3.html' }))).toBe('always');
    expect(store.decision(grant({ path: '/ws/4.html' }))).toBe('never');

    // Persisted JSON reflects the bounded set too.
    const reloaded = createPageGrantStore({ storage, maxEntries: 3 });
    expect(reloaded.size()).toBe(3);
    expect(reloaded.decision(grant({ path: '/ws/2.html' }))).toBeUndefined();
    expect(reloaded.decision(grant({ path: '/ws/1.html' }))).toBe('always');
    expect(reloaded.decision(grant({ path: '/ws/4.html' }))).toBe('never');
  });

  it('falls back safely on corrupt JSON, wrong version, missing storage, or QuotaExceededError', () => {
    // Corrupt JSON
    expect(() =>
      createPageGrantStore({ storage: memoryStorage({ [PAGE_GRANTS_KEY]: '{not json' }) }),
    ).not.toThrow();
    expect(
      createPageGrantStore({
        storage: memoryStorage({ [PAGE_GRANTS_KEY]: '{not json' }),
      }).decision(grant()),
    ).toBeUndefined();

    // Unknown schema version
    const future = createPageGrantStore({
      storage: memoryStorage({
        [PAGE_GRANTS_KEY]: JSON.stringify({
          version: 99,
          grants: [{ threadId: 'thread-A', host: null, path: '/ws/quiz.html', decision: 'always' }],
        }),
      }),
    });
    expect(future.decision(grant())).toBeUndefined();

    // Partially malformed entries: valid ones still hydrate, bad ones are skipped.
    const partial = createPageGrantStore({
      storage: memoryStorage({
        [PAGE_GRANTS_KEY]: JSON.stringify({
          version: 1,
          grants: [
            null,
            { threadId: '', host: null, path: '/ws/bad.html', decision: 'always' },
            { threadId: 'thread-A', host: 123, path: '/ws/bad2.html', decision: 'always' },
            { threadId: 'thread-A', host: null, path: '/ws/bad3.html', decision: 'maybe' },
            { threadId: 'thread-A', host: null, path: '/ws/good.html', decision: 'always' },
          ],
        }),
      }),
    });
    expect(partial.size()).toBe(1);
    expect(partial.decision(grant({ path: '/ws/good.html' }))).toBe('always');

    // Null storage (unavailable) still works in memory without throwing.
    const memoryOnly = createPageGrantStore({ storage: null });
    memoryOnly.decide(grant(), 'always');
    expect(memoryOnly.decision(grant())).toBe('always');

    // Throwing storage (QuotaExceededError / SecurityError) never crashes and reports failure honestly.
    const quotaError = Object.assign(new Error('quota exceeded'), { name: 'QuotaExceededError' });
    const failingStorage: GrantStorage = {
      getItem: () => {
        throw new Error('blocked');
      },
      setItem: () => {
        throw quotaError;
      },
      removeItem: () => {
        throw quotaError;
      },
    };
    const resilient = createPageGrantStore({ storage: failingStorage });
    expect(resilient.decide(grant(), 'always')).toBe(false);
    expect(resilient.decision(grant())).toBe('always');
    expect(resilient.revoke(grant())).toBe(false);
    expect(resilient.decision(grant())).toBeUndefined();
  });

  it('fails closed on quota errors so a blocked or revoked grant never reverts to Always after restart', () => {
    const grantA = grant({ path: '/ws/a.html' });
    const grantB = grant({ path: '/ws/b.html' });
    const data = new Map<string, string>();
    let maxBytes = Number.POSITIVE_INFINITY;
    const boundedStorage: GrantStorage = {
      getItem: (key) => data.get(key) ?? null,
      setItem: (key, value) => {
        if (value.length > maxBytes) {
          throw Object.assign(new Error('quota exceeded'), { name: 'QuotaExceededError' });
        }
        data.set(key, value);
      },
      removeItem: (key) => {
        data.delete(key);
      },
    };

    // 1. Persist A = Always, then constrain quota to exactly that payload's size.
    const store1 = createPageGrantStore({ storage: boundedStorage });
    expect(store1.decide(grantA, 'always')).toBe(true);
    maxBytes = data.get(PAGE_GRANTS_KEY)!.length;

    // 2. Adding B exceeds quota: fails cleanly (returns false) while staying in memory.
    expect(store1.decide(grantB, 'always')).toBe(false);
    expect(store1.decision(grantB)).toBe('always');

    // 3. Switching A to Never must NOT leave stale A = Always on disk: shrinks to [A = Never].
    expect(store1.decide(grantA, 'never')).toBe(true);
    const afterRestart = createPageGrantStore({ storage: boundedStorage });
    expect(afterRestart.decision(grantA)).toBe('never');
    expect(afterRestart.decision(grantB)).toBeUndefined();

    // 4. When quota is 0 bytes free (even a shrunk payload fails), removeItem clears stale Always.
    maxBytes = Number.POSITIVE_INFINITY;
    expect(afterRestart.decide(grantA, 'always')).toBe(true);
    maxBytes = 0;
    expect(afterRestart.decide(grantA, 'never')).toBe(false);
    expect(data.has(PAGE_GRANTS_KEY)).toBe(false);
    // Reload during this session preserves the unsaved Never in memory; restart asks again (never Always).
    afterRestart.reload();
    expect(afterRestart.decision(grantA)).toBe('never');
    const afterFullRestart = createPageGrantStore({ storage: boundedStorage });
    expect(afterFullRestart.decision(grantA)).toBeUndefined();

    // 5. Read-only storage (both setItem and removeItem throw) preserves restrictive choices across reload.
    maxBytes = Number.POSITIVE_INFINITY;
    expect(afterFullRestart.decide(grantA, 'always')).toBe(true);
    const readOnlyStorage: GrantStorage = {
      getItem: (key) => data.get(key) ?? null,
      setItem: () => {
        throw new Error('read-only');
      },
      removeItem: () => {
        throw new Error('read-only');
      },
    };
    const readOnlyStore = createPageGrantStore({ storage: readOnlyStorage });
    expect(readOnlyStore.decision(grantA)).toBe('always');
    expect(readOnlyStore.decide(grantA, 'never')).toBe(false);
    expect(readOnlyStore.isPersisted(grantA)).toBe(false);
    readOnlyStore.reload();
    expect(readOnlyStore.decision(grantA)).toBe('never');
    expect(readOnlyStore.revoke(grantA)).toBe(false);
    expect(readOnlyStore.isPersisted(grantA)).toBe(false);
    readOnlyStore.reload();
    expect(readOnlyStore.decision(grantA)).toBeUndefined();
  });

  it('retries and flushes pending restrictions once storage recovers so Never/revoke survive restart', () => {
    const grantA = grant({ path: '/ws/a.html' });
    const grantB = grant({ threadId: 'thread-B', path: '/ws/b.html' });
    const data = new Map<string, string>();
    let writable = true;
    const flakyStorage: GrantStorage = {
      getItem: (key) => data.get(key) ?? null,
      setItem: (key, value) => {
        if (!writable) throw new Error('storage temporarily unavailable');
        data.set(key, value);
      },
      removeItem: (key) => {
        if (!writable) throw new Error('storage temporarily unavailable');
        data.delete(key);
      },
    };

    // 1. Flush path: Always -> unwritable -> Never -> reload -> writable -> flush() -> restart restores Never.
    const store1 = createPageGrantStore({ storage: flakyStorage });
    expect(store1.decide(grantA, 'always')).toBe(true);
    writable = false;
    expect(store1.decide(grantA, 'never')).toBe(false);
    expect(store1.isPersisted(grantA)).toBe(false);
    store1.reload();
    expect(store1.decision(grantA)).toBe('never');
    writable = true;
    expect(store1.flush()).toBe(true);
    expect(store1.isPersisted(grantA)).toBe(true);
    expect(createPageGrantStore({ storage: flakyStorage }).decision(grantA)).toBe('never');

    // 2. Retry via repeated decide(..., 'never') once storage recovers.
    expect(store1.decide(grantA, 'always')).toBe(true);
    writable = false;
    expect(store1.decide(grantA, 'never')).toBe(false);
    store1.reload();
    writable = true;
    expect(store1.decide(grantA, 'never')).toBe(true);
    expect(store1.isPersisted(grantA)).toBe(true);
    expect(createPageGrantStore({ storage: flakyStorage }).decision(grantA)).toBe('never');

    // 3. Retry via repeated revoke() and revokeThread() once storage recovers.
    expect(store1.decide(grantA, 'always')).toBe(true);
    expect(store1.decide(grantB, 'always')).toBe(true);
    writable = false;
    expect(store1.revoke(grantA)).toBe(false);
    expect(store1.revokeThread(grantB.threadId)).toBe(false);
    store1.reload();
    expect(store1.decision(grantA)).toBeUndefined();
    expect(store1.decision(grantB)).toBeUndefined();
    writable = true;
    expect(store1.revoke(grantA)).toBe(true);
    expect(store1.revokeThread(grantB.threadId)).toBe(true);
    const restarted = createPageGrantStore({ storage: flakyStorage });
    expect(restarted.decision(grantA)).toBeUndefined();
    expect(restarted.decision(grantB)).toBeUndefined();

    // 4. Deferred recency timer also notifies subscribers when recovering unsaved restrictions,
    //    without notifying on recency-only flushes.
    vi.useFakeTimers();
    try {
      const store2 = createPageGrantStore({ storage: flakyStorage, recencyFlushMs: 250 });
      expect(store2.decide(grantA, 'always')).toBe(true);
      expect(store2.decide(grantB, 'always')).toBe(true);
      writable = false;
      expect(store2.decide(grantB, 'never')).toBe(false);
      expect(store2.isPersisted(grantB)).toBe(false);

      const heard = vi.fn();
      const stop = store2.subscribe(heard);
      const versionBefore = store2.version();
      // Reading grantA (non-newest) schedules the deferred recency flush.
      expect(store2.decision(grantA)).toBe('always');
      writable = true;
      vi.advanceTimersByTime(250);
      expect(store2.isPersisted(grantB)).toBe(true);
      expect(heard).toHaveBeenCalledTimes(1);
      expect(store2.version()).toBe(versionBefore + 1);

      // A recency-only flush (nothing unsaved) does NOT notify subscribers.
      heard.mockClear();
      expect(store2.decision(grantB)).toBe('never');
      vi.advanceTimersByTime(250);
      expect(heard).not.toHaveBeenCalled();
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it('persists LRU read recency across restarts via deferred flush without writing synchronously on read', () => {
    vi.useFakeTimers();
    try {
      const data = new Map<string, string>();
      const setItem = vi.fn((key: string, value: string) => {
        data.set(key, value);
      });
      const storage: GrantStorage = {
        getItem: (key) => data.get(key) ?? null,
        setItem,
        removeItem: (key) => {
          data.delete(key);
        },
      };
      const grantA = grant({ path: '/ws/a.html' });
      const grantB = grant({ path: '/ws/b.html' });
      const grantC = grant({ path: '/ws/c.html' });

      const store1 = createPageGrantStore({ storage, maxEntries: 2, recencyFlushMs: 500 });
      store1.decide(grantA, 'always');
      store1.decide(grantB, 'always');
      setItem.mockClear();

      // Reading A refreshes its LRU position without writing synchronously during render.
      expect(store1.decision(grantA)).toBe('always');
      expect(setItem).not.toHaveBeenCalled();

      // Coalesced deferred flush persists the refreshed recency order.
      vi.advanceTimersByTime(500);
      expect(setItem).toHaveBeenCalledTimes(1);

      // Reconstruct the store (simulating restart) and insert C: B (true LRU) is evicted, A stays.
      const store2 = createPageGrantStore({ storage, maxEntries: 2, recencyFlushMs: 500 });
      store2.decide(grantC, 'always');
      expect(store2.decision(grantA)).toBe('always');
      expect(store2.decision(grantB)).toBeUndefined();
      expect(store2.decision(grantC)).toBe('always');

      // Explicit flush() (used on pagehide/beforeunload) also persists read recency before timer elapses.
      setItem.mockClear();
      expect(store2.decision(grantA)).toBe('always');
      expect(setItem).not.toHaveBeenCalled();
      expect(store2.flush()).toBe(true);
      expect(setItem).toHaveBeenCalledTimes(1);

      const store3 = createPageGrantStore({ storage, maxEntries: 2, recencyFlushMs: 500 });
      store3.decide(grantB, 'always');
      expect(store3.decision(grantA)).toBe('always');
      expect(store3.decision(grantC)).toBeUndefined();
      expect(store3.decision(grantB)).toBe('always');
    } finally {
      vi.useRealTimers();
    }
  });

  it('retains pending recency state across failed flushes and evicts the true LRU after recovery and restart', () => {
    const data = new Map<string, string>();
    let writable = true;
    const setItem = vi.fn((key: string, value: string) => {
      if (!writable) throw new Error('quota exceeded');
      data.set(key, value);
    });
    const storage: GrantStorage = {
      getItem: (key) => data.get(key) ?? null,
      setItem,
      removeItem: (key) => {
        if (!writable) throw new Error('quota exceeded');
        data.delete(key);
      },
    };
    const grantA = grant({ path: '/ws/a.html' });
    const grantB = grant({ path: '/ws/b.html' });
    const grantC = grant({ path: '/ws/c.html' });

    const store1 = createPageGrantStore({ storage, maxEntries: 2 });
    expect(store1.decide(grantA, 'always')).toBe(true);
    expect(store1.decide(grantB, 'always')).toBe(true);
    setItem.mockClear();

    // Reading A refreshes recency; a failed flush keeps recency dirty for retry.
    expect(store1.decision(grantA)).toBe('always');
    writable = false;
    expect(store1.flush()).toBe(false);
    expect(setItem).toHaveBeenCalledTimes(1);

    // Once storage recovers, the next flush persists the refreshed order [B, A].
    writable = true;
    expect(store1.flush()).toBe(true);
    expect(setItem).toHaveBeenCalledTimes(2);

    // Restart and insert C: B (true LRU) is evicted while A stays.
    const store2 = createPageGrantStore({ storage, maxEntries: 2 });
    expect(store2.decide(grantC, 'always')).toBe(true);
    expect(store2.decision(grantA)).toBe('always');
    expect(store2.decision(grantB)).toBeUndefined();
    expect(store2.decision(grantC)).toBe('always');
  });

  it('notifies subscribers whenever durability changes during fallback clearing, retry, or same-decision reload', () => {
    const grantA = grant({ path: '/ws/a.html' });
    const grantB = grant({ path: '/ws/b.html' });
    const data = new Map<string, string>();
    let allowSet = true;
    let allowRemove = true;
    const storage: GrantStorage = {
      getItem: (key) => data.get(key) ?? null,
      setItem: (key, value) => {
        if (!allowSet) throw new Error('write blocked');
        data.set(key, value);
      },
      removeItem: (key) => {
        if (!allowRemove) throw new Error('remove blocked');
        data.delete(key);
      },
    };

    // 1. Fallback clear on flush() demotes A from persisted -> session-only and notifies subscribers.
    const store = createPageGrantStore({ storage });
    expect(store.decide(grantA, 'always')).toBe(true);
    expect(store.decide(grantB, 'always')).toBe(true);
    allowSet = false;
    allowRemove = false;
    expect(store.decide(grantB, 'never')).toBe(false);
    expect(store.isPersisted(grantA)).toBe(true);
    expect(store.isPersisted(grantB)).toBe(false);

    const heard = vi.fn();
    const stop = store.subscribe(heard);
    allowRemove = true;
    expect(store.flush()).toBe(false);
    expect(data.has(PAGE_GRANTS_KEY)).toBe(false);
    expect(store.isPersisted(grantA)).toBe(false);
    expect(store.isPersisted(grantB)).toBe(false);
    expect(heard).toHaveBeenCalledTimes(1);

    // 2. Same-decision reload transitioning durability from session-only -> persisted notifies without bumping epoch.
    heard.mockClear();
    const store2 = createPageGrantStore({ storage });
    allowSet = false;
    allowRemove = false;
    expect(store2.decide(grantA, 'always')).toBe(false);
    expect(store2.isPersisted(grantA)).toBe(false);
    const epochBefore = store2.epoch(grantA);
    const heard2 = vi.fn();
    const stop2 = store2.subscribe(heard2);

    data.set(
      PAGE_GRANTS_KEY,
      JSON.stringify({
        version: PAGE_GRANTS_SCHEMA_VERSION,
        grants: [
          {
            threadId: grantA.threadId,
            host: grantA.host,
            path: grantA.path,
            decision: 'always',
            updatedAt: Date.now(),
          },
        ],
      }),
    );
    store2.reload();
    expect(store2.decision(grantA)).toBe('always');
    expect(store2.isPersisted(grantA)).toBe(true);
    expect(store2.epoch(grantA)).toBe(epochBefore);
    expect(heard2).toHaveBeenCalledTimes(1);

    // 3. Re-running reload() when neither decision nor durability changed stays silent.
    heard2.mockClear();
    store2.reload();
    expect(heard2).not.toHaveBeenCalled();
    stop();
    stop2();
  });

  it('syncs external localStorage changes on window storage events', () => {
    decidePage(grant(), 'always');
    const before = pageEpoch(grant());
    localStorage.setItem(
      PAGE_GRANTS_KEY,
      JSON.stringify({
        version: PAGE_GRANTS_SCHEMA_VERSION,
        grants: [
          {
            threadId: 'thread-A',
            host: null,
            path: '/ws/quiz.html',
            decision: 'never',
            updatedAt: Date.now(),
          },
        ],
      }),
    );
    window.dispatchEvent(new StorageEvent('storage', { key: PAGE_GRANTS_KEY }));
    expect(pageDecision(grant())).toBe('never');
    expect(pageEpoch(grant())).not.toBe(before);
  });

  it('names a document as the preview and the editor both key it', () => {
    expect(previewDocumentPath('/ws/quiz.html', '/ws/')).toBe('/ws/quiz.html');
    expect(previewDocumentPath('quiz.html', '/ws/')).toBe('/ws/quiz.html');
    expect(previewDocumentPath('quiz.html', '/ws')).toBe('/ws/quiz.html');
    expect(previewDocumentPath('C:\\work\\quiz.html', 'C:\\work\\')).toBe('C:\\work\\quiz.html');
    expect(previewDocumentPath('quiz.html', 'C:\\work\\')).toBe('C:\\work/quiz.html');
    expect(previewDocumentPath('quiz.html')).toBe('quiz.html');
  });

  it('tells its subscribers of every change, and only of changes', () => {
    const heard = vi.fn();
    const stop = subscribePageGrants(heard);
    const before = pageGrantsVersion();
    decidePage(grant(), 'always');
    // The same answer again changes nothing.
    decidePage(grant(), 'always');
    // A reset is a change even with no answer to drop: replies held under it lapse.
    revokePage(grant({ threadId: 'thread-B' }));
    revokePage(grant());
    stop();
    decidePage(grant(), 'always');
    expect(heard).toHaveBeenCalledTimes(3);
    expect(pageGrantsVersion()).toBe(before + 4);
  });

  it('moves a file’s epoch on each reset that covers it, and on no other', () => {
    const file = grant();
    const other = grant({ path: '/ws/other.html' });
    const elsewhere = grant({ threadId: 'thread-B' });
    const epoch = pageEpoch(file);
    const otherEpoch = pageEpoch(other);
    const elsewhereEpoch = pageEpoch(elsewhere);
    // An answer is no reset.
    decidePage(file, 'always');
    expect(pageEpoch(file)).toBe(epoch);
    // Revoke covers the file in its thread only.
    revokePage(file);
    const revoked = pageEpoch(file);
    expect(revoked).not.toBe(epoch);
    expect(pageEpoch(other)).toBe(otherEpoch);
    expect(pageEpoch(elsewhere)).toBe(elsewhereEpoch);
    // Targeted lapse drops held replies for that thread+file without removing its grant.
    decidePage(file, 'always');
    lapsePageReplies(file);
    const lapsed = pageEpoch(file);
    expect(lapsed).not.toBe(revoked);
    expect(pageDecision(file)).toBe('always');
    expect(pageEpoch(other)).toBe(otherEpoch);
    expect(pageEpoch(elsewhere)).toBe(elsewhereEpoch);
    // Thread deletion covers every file in that thread only.
    decidePage(other, 'always');
    revokeThreadPageGrants('thread-A');
    expect(pageEpoch(file)).not.toBe(lapsed);
    expect(pageEpoch(other)).not.toBe(otherEpoch);
    expect(pageEpoch(elsewhere)).toBe(elsewhereEpoch);
    // Global lapse (e.g., turning pageReplies off) covers everything while keeping saved grants.
    decidePage(elsewhere, 'always');
    lapsePageReplies();
    expect(pageEpoch(elsewhere)).not.toBe(elsewhereEpoch);
    expect(pageDecision(elsewhere)).toBe('always');
  });
});
