// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  createTranscriptCache,
  overRows,
  type TranscriptPage,
  type TranscriptRange,
} from '../src/transcripts';
import { fromTurns, keepWhole, mayBeCut, type TurnEntry } from '../src/transcriptView';
import { findTranscriptItem } from '../src/riverPilotLinks';
import type { Changes } from '../src/rows';
import type { Item } from '../src/types';

const invoke = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', () => ({ invoke }));

const { DaemonCapabilities } = await import('../src/hooks');
const { rowsStore } = await import('../src/rows');
const { resetTurnPaging, useTurns } = await import('../src/useTurns');

function item(seq: number, patch: Partial<Item> = {}): Item {
  return {
    id: `item-${seq}`,
    seq,
    threadId: 'a',
    kind: 'tool',
    state: 'complete',
    text: '',
    ...patch,
  };
}

const changes = (items: Item[]): Changes => ({
  threads: [],
  deletedThreads: [],
  items,
  deletedItems: [],
  queued: [],
  events: [],
  touched: new Map(),
});

function rowsCache(threads = 64) {
  const fetchPage = vi.fn<(threadId: string, before?: number) => Promise<TranscriptPage>>();
  const fetchRange = vi.fn((threadId: string, range: TranscriptRange): Promise<TranscriptPage> =>
    Promise.resolve({
      threadId,
      items:
        'from' in range
          ? [range.from, range.from + 1, range.from + 2].map((seq) => item(seq))
          : [item(7, { id: range.item })],
      before: null,
    }),
  );
  const cache = createTranscriptCache(
    fetchPage,
    { threads, bytes: 1 << 30 },
    () => false,
    () => false,
    fetchRange,
  );
  return { cache, fetchPage, fetchRange };
}

describe('a transcript shown from its rows', () => {
  it('is loaded at once and reads no page', () => {
    const { cache, fetchPage } = rowsCache();
    cache.rows('a');
    const off = cache.subscribe('a', () => {});
    void cache.earlier('a');
    void cache.prefetch(['a']);
    cache.reread(['a']);
    expect(cache.get('a')).toMatchObject({ loaded: true, loading: false, before: null });
    expect(fetchPage).not.toHaveBeenCalled();
    off();
  });

  it('holds every item the change log brings after it opened', () => {
    const { cache } = rowsCache();
    cache.rows('a');
    cache.applyRows(changes([item(900, { kind: 'assistant', text: 'New' })]));
    expect(cache.get('a').items.map((entry) => entry.id)).toEqual(['item-900']);
  });

  it('reads a span once, and keeps it across a switch away and back', async () => {
    const { cache, fetchRange } = rowsCache();
    cache.rows('a');
    const off = cache.subscribe('a', () => {});
    await Promise.all([cache.span('a', 10, 12), cache.span('a', 10, 12)]);
    expect(fetchRange).toHaveBeenCalledTimes(1);
    expect(fetchRange).toHaveBeenCalledWith('a', { from: 10, through: 12 });
    off();
    cache.rows('b');
    cache.rows('a');
    await cache.span('a', 10, 12);
    expect(fetchRange).toHaveBeenCalledTimes(1);
    expect(cache.get('a').items.map((entry) => entry.seq)).toEqual([10, 11, 12]);
    expect([...(cache.get('a').spans ?? [])]).toEqual([[10, 12]]);
  });

  it('is dropped only past the budget of idle threads', async () => {
    const { cache } = rowsCache(1);
    cache.rows('a');
    await cache.span('a', 10, 12);
    cache.rows('b');
    await cache.span('b', 20, 22);
    await Promise.resolve();
    expect(cache.get('b').items).toHaveLength(3);
    expect(cache.get('a').items).toHaveLength(0);
  });

  it('keeps a finished copy over a running one the span read', async () => {
    const { cache, fetchRange } = rowsCache();
    fetchRange.mockResolvedValueOnce({
      threadId: 'a',
      items: [item(10), item(11, { state: 'running', text: '' }), item(12)],
      before: null,
    });
    cache.rows('a');
    cache.applyRows(changes([item(11, { state: 'complete', text: 'done' })]));
    await cache.span('a', 10, 12);
    expect(cache.get('a').items.find((entry) => entry.seq === 11)?.text).toBe('done');
  });

  it('drops its items and spans on a reread, so open spans read again', async () => {
    const { cache, fetchRange } = rowsCache();
    cache.rows('a');
    await cache.span('a', 10, 12);
    cache.reread(['a']);
    expect(cache.get('a')).toMatchObject({ items: [], loaded: true });
    expect(cache.get('a').spans).toBeUndefined();
    await cache.span('a', 10, 12);
    expect(fetchRange).toHaveBeenCalledTimes(2);
  });

  it('keeps an item deleted while its span was read out of it', async () => {
    const { cache } = rowsCache();
    cache.rows('a');
    const read = cache.span('a', 10, 12);
    cache.applyRows({ ...changes([]), deletedItems: [{ threadId: 'a', id: 'item-11' }] });
    await read;
    expect(cache.get('a').items.map((entry) => entry.seq)).toEqual([10, 12]);
  });

  it('is read by page again once it is no longer shown from its rows', async () => {
    const { cache, fetchPage } = rowsCache();
    fetchPage.mockResolvedValue({ threadId: 'a', items: [item(5)], before: null });
    cache.rows('a');
    await cache.ensure('a');
    expect(fetchPage).not.toHaveBeenCalled();
    cache.pages('a');
    await cache.ensure('a');
    expect(fetchPage).toHaveBeenCalledTimes(1);
    expect(cache.get('a').items.map((entry) => entry.seq)).toEqual([5]);
  });

  it('keeps a later write held over an older one a range read brings, and nothing a reread voided', async () => {
    const { cache, fetchRange } = rowsCache();
    cache.rows('a');
    let resolve!: (page: TranscriptPage) => void;
    fetchRange.mockReturnValueOnce(new Promise((done) => (resolve = done)));
    const read = cache.span('a', 10, 12);
    cache.applyRows(changes([item(11, { rev: 2, text: 'New body' })]));
    resolve({ threadId: 'a', items: [item(11, { rev: 1, text: 'Old body' })], before: null });
    await read;
    expect(cache.get('a').items.find((entry) => entry.seq === 11)?.text).toBe('New body');

    let answer!: (page: TranscriptPage) => void;
    fetchRange.mockReturnValueOnce(new Promise((done) => (answer = done)));
    const located = cache.item('a', 'gone');
    cache.reread(['a']);
    answer({ threadId: 'a', items: [item(30, { id: 'gone' })], before: null });
    expect(await located).toBe(30);
    expect(cache.get('a').items).toEqual([]);
  });

  it('finds an item a link names by reading it, not by paging', async () => {
    const { cache, fetchPage, fetchRange } = rowsCache();
    cache.rows('a');
    expect((await findTranscriptItem(cache, 'a', 'deep'))?.seq).toBe(7);
    expect(fetchRange).toHaveBeenCalledWith('a', { item: 'deep' });
    expect(fetchPage).not.toHaveBeenCalled();
  });

  it("reads a link's item by item once its thread turns to rows while a page is read", async () => {
    const { cache, fetchPage, fetchRange } = rowsCache();
    let land!: (page: TranscriptPage) => void;
    fetchPage.mockReturnValueOnce(new Promise((done) => (land = done)));
    const found = findTranscriptItem(cache, 'a', 'deep');
    await Promise.resolve();
    cache.rows('a');
    land({ threadId: 'a', items: [item(90)], before: 90 });
    expect((await found)?.seq).toBe(7);
    expect(fetchRange).toHaveBeenCalledWith('a', { item: 'deep' });
  });

  it("reads a link's item again when a reread voids the read in flight", async () => {
    const { cache, fetchRange } = rowsCache();
    cache.rows('a');
    let land!: (page: TranscriptPage) => void;
    fetchRange.mockReturnValueOnce(new Promise((done) => (land = done)));
    const found = findTranscriptItem(cache, 'a', 'deep');
    await Promise.resolve();
    cache.reread(['a']);
    land({ threadId: 'a', items: [item(7, { id: 'deep' })], before: null });
    expect((await found)?.seq).toBe(7);
    expect(fetchRange).toHaveBeenCalledTimes(2);
  });

  it('reads a span again through its new end when it grew while its first read was under way', async () => {
    const { cache, fetchRange } = rowsCache();
    cache.rows('a');
    let land!: (page: TranscriptPage) => void;
    fetchRange.mockReturnValueOnce(new Promise((done) => (land = done)));
    const first = cache.span('a', 3, 64);
    const grown = cache.span('a', 3, 65);
    land({ threadId: 'a', items: [item(3)], before: null });
    await first;
    await grown;
    expect(fetchRange.mock.calls.map(([, range]) => range)).toEqual([
      { from: 3, through: 64 },
      { from: 3, through: 65 },
    ]);
    expect(cache.get('a').spans?.get(3)).toBe(65);
  });

  it('finds the seq of an item to jump to', async () => {
    const { cache, fetchRange } = rowsCache();
    expect(await cache.item('a', 'deep')).toBe(7);
    expect(fetchRange).toHaveBeenCalledWith('a', { item: 'deep' });
  });
});

describe('a thread read whole by page', () => {
  afterEach(() => resetTurnPaging());

  it('takes from the tail only the rows its pages reach, so a fold does not bring older rows cut', () => {
    const entry = (seq: number) => ({
      seq: 100 + seq,
      tbl: 'turns',
      key: JSON.stringify(['f', seq]),
      row: {
        thread_id: 'f',
        seq,
        through: seq,
        items: 1,
        shown: 1,
        body: {
          entries: [{ kind: 'assistant', id: `r${seq}`, seq, state: 'complete', text: 'Hi' }],
        },
      },
    });
    rowsStore.holdTurns('f');
    rowsStore.floorTurns('f', Infinity);
    rowsStore.apply({ entries: [entry(10), entry(50)], through: 0 });
    expect(rowsStore.get().turns.get('f')?.size).toBe(0);
    rowsStore.floorTurns('f', 40);
    rowsStore.apply({ entries: [entry(10), entry(50)], through: 0 });
    expect([...(rowsStore.get().turns.get('f')?.keys() ?? [])]).toEqual([50]);
    rowsStore.releaseTurns('f');
  });

  it('takes a refold row that starts below the floor but reaches the rows read, with the deletion of the row it replaces', () => {
    const row = (seq: number, through: number, ids: string[], logSeq: number) => ({
      seq: logSeq,
      tbl: 'turns',
      key: JSON.stringify(['q', seq]),
      row: {
        thread_id: 'q',
        seq,
        through,
        items: ids.length,
        shown: ids.length,
        body: {
          entries: ids.map((id, index) => ({
            kind: 'assistant',
            id,
            seq: seq + index,
            state: 'complete',
            text: id,
          })),
        },
      },
    });
    rowsStore.holdTurns('q');
    rowsStore.settleTurns('q', [row(100, 101, ['a', 'b'], 50)], 100, 50);
    rowsStore.apply({
      entries: [
        row(90, 101, ['older', 'a', 'b'], 60),
        { seq: 61, tbl: 'turns', key: JSON.stringify(['q', 100]), row: null },
      ],
      through: 0,
    });
    const held = rowsStore.get().turns.get('q');
    expect([...(held?.keys() ?? [])]).toEqual([90]);
    expect(held?.get(90)?.map((entry) => entry.id)).toEqual(['older', 'a', 'b']);
    rowsStore.releaseTurns('q');
  });

  it('keeps a refold row reaching the rows read that arrives while a read is pending, even when the read fails', () => {
    const row = (seq: number, through: number, ids: string[], logSeq: number) => ({
      seq: logSeq,
      tbl: 'turns',
      key: JSON.stringify(['r', seq]),
      row: {
        thread_id: 'r',
        seq,
        through,
        items: ids.length,
        shown: ids.length,
        body: {
          entries: ids.map((id, index) => ({
            kind: 'assistant',
            id,
            seq: seq + index,
            state: 'complete',
            text: id,
          })),
        },
      },
    });
    rowsStore.holdTurns('r');
    rowsStore.settleTurns('r', [row(100, 101, ['a', 'b'], 50)], 100, 50);
    rowsStore.readingTurns('r');
    rowsStore.apply({
      entries: [
        row(90, 101, ['older', 'a', 'b'], 60),
        { seq: 61, tbl: 'turns', key: JSON.stringify(['r', 100]), row: null },
      ],
      through: 0,
    });
    rowsStore.settleTurns('r', [], 100, Infinity);
    const held = rowsStore.get().turns.get('r');
    expect([...(held?.keys() ?? [])]).toEqual([90]);
    rowsStore.releaseTurns('r');
  });

  it('lays tail rows newer than a page read in flight over it when it lands', () => {
    const row = (seq: number, logSeq: number, text: string) => ({
      seq: logSeq,
      tbl: 'turns',
      key: JSON.stringify(['g', seq]),
      row: {
        thread_id: 'g',
        seq,
        through: seq,
        items: 1,
        shown: 1,
        body: { entries: [{ kind: 'assistant', id: `r${seq}`, seq, state: 'complete', text }] },
      },
    });
    rowsStore.holdTurns('g');
    rowsStore.floorTurns('g', Infinity);
    rowsStore.readingTurns('g');
    rowsStore.apply({ entries: [row(50, 300, 'newer'), row(60, 301, 'new row')], through: 0 });
    expect(rowsStore.get().turns.get('g')?.size).toBe(0);
    rowsStore.settleTurns('g', [row(50, 250, 'page')], 50, 250);
    const held = rowsStore.get().turns.get('g');
    expect([...(held?.keys() ?? [])].sort()).toEqual([50, 60]);
    expect((held?.get(50)?.[0] as { text: string }).text).toBe('newer');
    rowsStore.releaseTurns('g');
  });

  it('takes a page read again at the same log seq, which may carry newer running text, but not over a later row', () => {
    const reply = (text: string, logSeq: number) => ({
      seq: logSeq,
      tbl: 'turns',
      key: JSON.stringify(['k', 9]),
      row: {
        thread_id: 'k',
        seq: 9,
        through: 9,
        items: 1,
        shown: 1,
        body: { entries: [{ kind: 'assistant', id: 'r', seq: 9, state: 'running', text }] },
      },
    });
    const text = () =>
      (rowsStore.get().turns.get('k')?.get(9)?.[0] as { text: string } | undefined)?.text;
    rowsStore.holdTurns('k');
    rowsStore.settleTurns('k', [reply('So', 40)], 9, 40);
    expect(text()).toBe('So');
    rowsStore.settleTurns('k', [reply('So far', 40)], 9, 40);
    expect(text()).toBe('So far');
    rowsStore.apply({ entries: [reply('Done', 41)], through: 0 });
    rowsStore.settleTurns('k', [reply('So far', 40)], 9, 40);
    expect(text()).toBe('Done');
    rowsStore.releaseTurns('k');
  });

  it("keeps a page's running text in a row the tail sent again before the page landed", () => {
    const row = (text: string, logSeq: number) => ({
      seq: logSeq,
      tbl: 'turns',
      key: JSON.stringify(['m', 9]),
      row: {
        thread_id: 'm',
        seq: 9,
        through: 9,
        items: 2,
        shown: 1,
        body: {
          entries: [{ kind: 'assistant', id: 'r', seq: 9, state: 'running', text, rev: 2 }],
        },
      },
    });
    rowsStore.holdTurns('m');
    rowsStore.apply({ entries: [row('', 101)], through: 0 });
    rowsStore.settleTurns('m', [row('So far', 100)], 9, 100);
    const entry = rowsStore.get().turns.get('m')?.get(9)?.[0] as { text: string };
    expect(entry.text).toBe('So far');
    rowsStore.releaseTurns('m');
  });

  it("keeps a page's running text in the row a refold moved its item to before the page landed", () => {
    const row = (seq: number, text: string, logSeq: number) => ({
      seq: logSeq,
      tbl: 'turns',
      key: JSON.stringify(['n', seq]),
      row: {
        thread_id: 'n',
        seq,
        through: 9,
        items: 2,
        shown: 1,
        body: {
          entries: [{ kind: 'assistant', id: 'r', seq: 9, state: 'running', text, rev: 2 }],
        },
      },
    });
    rowsStore.holdTurns('n');
    rowsStore.apply({ entries: [row(9, '', 101)], through: 0 });
    rowsStore.settleTurns('n', [row(5, 'So far', 100)], 5, 100);
    const entry = rowsStore.get().turns.get('n')?.get(9)?.[0] as { text: string };
    expect(entry.text).toBe('So far');
    rowsStore.releaseTurns('n');
  });

  it('keeps the whole strings of a page when a newer cut copy of its row waited for it', () => {
    const output = JSON.stringify({ id: 'p', title: 'Plan', summary: 's'.repeat(2000) });
    const card = (text: string, logSeq: number) => ({
      seq: logSeq,
      tbl: 'turns',
      key: JSON.stringify(['h', 7]),
      row: {
        thread_id: 'h',
        seq: 7,
        through: 7,
        items: 1,
        shown: 1,
        body: {
          entries: [
            {
              kind: 'tool',
              id: 'plan',
              seq: 7,
              state: 'complete',
              text: '',
              rev: 3,
              tool: { name: 'create_plan', arguments: {}, output: text },
            },
          ],
        },
      },
    });
    rowsStore.holdTurns('h');
    rowsStore.floorTurns('h', Infinity);
    rowsStore.readingTurns('h');
    rowsStore.apply({ entries: [card(output.slice(0, 1024), 300)], through: 0 });
    rowsStore.settleTurns('h', [card(output, 250)], 7, 250);
    const entry = rowsStore.get().turns.get('h')?.get(7)?.[0] as { tool: { output: string } };
    expect(entry.tool.output).toBe(output);
    rowsStore.releaseTurns('h');
  });
});

describe('keepWhole', () => {
  const whole = 'w'.repeat(3000);
  const cut = whole.slice(0, 1024);
  const reply = (text: string, extra: object = {}): TurnEntry =>
    ({ kind: 'assistant', id: 'r', seq: 5, state: 'complete', text, ...extra }) as TurnEntry;

  it('keeps the whole text of an entry the change log sends again cut', () => {
    const [kept] = keepWhole([reply(cut, { textBytes: 3000 })], new Map([['r', reply(whole)]]));
    expect(kept).toEqual(reply(whole));
  });

  it('keeps the cut of a row whose item changed since the whole copy', () => {
    const longer = `${cut}${'x'.repeat(3072)}`;
    const incoming = reply(longer.slice(0, 1024), { textBytes: 4096 });
    expect(keepWhole([incoming], new Map([['r', reply(whole)]]))).toEqual([incoming]);
    const rewritten = reply(cut, { textBytes: 3000, rev: 2 });
    expect(keepWhole([rewritten], new Map([['r', reply(whole, { rev: 1 })]]))).toEqual([rewritten]);
  });

  it("keeps a running reply's text so far when a refold sends its row again", () => {
    const running = (text: string) =>
      ({ kind: 'assistant', id: 'r', seq: 5, state: 'running', text, rev: 4 }) as TurnEntry;
    expect(keepWhole([running('')], new Map([['r', running('So far')]]))).toEqual([
      running('So far'),
    ]);
  });

  it('takes a changed text as it comes', () => {
    const [kept] = keepWhole([reply('Other')], new Map([['r', reply(whole)]]));
    expect(kept).toEqual(reply('Other'));
  });
});

describe('overRows', () => {
  const whole = 'w'.repeat(3000);
  const question = (answer: string, rev: number): Item => ({
    id: 'ask',
    threadId: 'a',
    kind: 'question',
    state: 'resolved',
    text: 'Ship it?',
    seq: 4,
    rev,
    request: {
      id: 'ask',
      question: true,
      questions: [
        { id: 'ask', question: 'Ship it?', options: [], answer: { selected: [], text: answer } },
      ],
    },
  });

  it('shows a resolved question read whole over the cut copy its row holds of the same write', () => {
    const [shown] = overRows([question(whole.slice(0, 1024), 2)], [question(whole, 2)]);
    expect(shown.request?.questions?.[0].answer?.text).toBe(whole);
  });

  it("keeps a row's copy of a newer write than the one read whole", () => {
    const row = question('later', 3);
    expect(overRows([row], [question(whole, 2)])).toEqual([row]);
  });
});

describe('mayBeCut', () => {
  const card = (output: string) =>
    ({
      kind: 'tool',
      id: 'plan',
      seq: 7,
      state: 'complete',
      text: '',
      tool: { name: 'create_plan', arguments: {}, output },
    }) as TurnEntry;

  it('names an entry whose card output a row cut, though its text has no cut length', () => {
    const output = JSON.stringify({ id: 'p', title: 'Plan', summary: 's'.repeat(2000) });
    expect(mayBeCut(card(output.slice(0, 1024)))).toBe(true);
  });

  it('leaves whole entries and short strings alone', () => {
    expect(mayBeCut(card('{"id":"p"}'))).toBe(false);
    expect(mayBeCut(card('x'.repeat(5000)))).toBe(false);
  });
});

describe('useTurns', () => {
  beforeEach(() => vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true));
  afterEach(() => {
    vi.unstubAllGlobals();
    resetTurnPaging();
    invoke.mockReset();
  });

  function Probe({
    threadId,
    show,
  }: {
    threadId: string;
    show: (rows: ReturnType<typeof useTurns>) => void;
  }) {
    show(useTurns(threadId, true, true));
    return null;
  }

  const turnsRow = (threadId: string, seq: number) => ({
    seq: 1,
    tbl: 'turns',
    key: JSON.stringify([threadId, seq]),
    row: {
      thread_id: threadId,
      seq,
      through: seq,
      items: 1,
      shown: 1,
      body: { entries: [{ kind: 'assistant', id: `r${seq}`, seq, state: 'complete', text: 'Hi' }] },
    },
  });

  it('reads whole rows by bytes, the next older on demand, and nothing again on return', async () => {
    invoke.mockImplementation((command: string, args: { args: { before?: number } }) => {
      expect(command).toBe('pull');
      return Promise.resolve(
        args.args.before === undefined
          ? { entries: [turnsRow('a', 50)], before: 50 }
          : { entries: [turnsRow('a', 10)], before: null },
      );
    });
    let latest: ReturnType<typeof useTurns> | undefined;
    const show = (rows: ReturnType<typeof useTurns>) => {
      latest = rows;
    };
    const view = (
      <DaemonCapabilities value={['pull', 'transcript_rows']}>
        <Probe threadId="a" show={show} />
      </DaemonCapabilities>
    );
    const root = createRoot(document.createElement('div'));
    await act(async () => root.render(view));
    expect(invoke).toHaveBeenCalledTimes(1);
    const first = invoke.mock.calls[0][1].args;
    expect(first).toMatchObject({ threadId: 'a', full: true });
    expect(first.limitBytes).toBeGreaterThan(0);
    expect(first).not.toHaveProperty('limitRows');
    expect(latest?.entries?.map((entry) => entry.id)).toEqual(['r50']);
    expect(latest?.before).toBe(50);

    await act(() => latest!.loadOlder());
    expect(invoke.mock.calls[1][1].args).toMatchObject({ threadId: 'a', before: 50, full: true });
    expect(latest?.entries?.map((entry) => entry.id)).toEqual(['r10', 'r50']);
    expect(latest?.before).toBe(null);

    // A reconnect that may have skipped change-log rows reads the newest rows
    // whole again, keeping the cursor of the older ones.
    await act(async () => rowsStore.invalidate());
    await act(async () => {});
    expect(invoke).toHaveBeenCalledTimes(3);
    expect(invoke.mock.calls[2][1].args).toMatchObject({ threadId: 'a', full: true });
    expect(invoke.mock.calls[2][1].args).not.toHaveProperty('before');
    expect(latest?.before).toBe(null);
    expect(latest?.entries?.map((entry) => entry.id)).toEqual(['r10', 'r50']);

    await act(async () => root.unmount());
    const again = createRoot(document.createElement('div'));
    await act(async () => again.render(view));
    expect(invoke).toHaveBeenCalledTimes(3);
    expect(latest?.entries?.map((entry) => entry.id)).toEqual(['r10', 'r50']);
    expect(rowsStore.get().turns.has('a')).toBe(true);
    await act(async () => again.unmount());
  });

  it('retries a failed refresh of the newest rows, on Retry and on return', async () => {
    let fail = false;
    invoke.mockImplementation(() =>
      fail
        ? Promise.reject(new Error('offline'))
        : Promise.resolve({ entries: [turnsRow('b', 50)], before: null }),
    );
    let latest: ReturnType<typeof useTurns> | undefined;
    const show = (rows: ReturnType<typeof useTurns>) => {
      latest = rows;
    };
    const view = (
      <DaemonCapabilities value={['pull', 'transcript_rows']}>
        <Probe threadId="b" show={show} />
      </DaemonCapabilities>
    );
    const root = createRoot(document.createElement('div'));
    await act(async () => root.render(view));
    expect(latest?.before).toBe(null);

    fail = true;
    await act(async () => rowsStore.invalidate());
    await act(async () => {});
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(latest?.error).toContain('offline');

    fail = false;
    await act(() => latest!.loadOlder());
    expect(invoke).toHaveBeenCalledTimes(3);
    expect(invoke.mock.calls[2][1].args).not.toHaveProperty('before');
    expect(latest?.error).toBeUndefined();

    fail = true;
    await act(async () => rowsStore.invalidate());
    await act(async () => {});
    expect(invoke).toHaveBeenCalledTimes(4);
    await act(async () => root.unmount());
    fail = false;
    const again = createRoot(document.createElement('div'));
    await act(async () => again.render(view));
    expect(invoke).toHaveBeenCalledTimes(5);
    expect(invoke.mock.calls[4][1].args).not.toHaveProperty('before');
    expect(latest?.error).toBeUndefined();
    await act(async () => again.unmount());
  });
});

describe('fromTurns videos', () => {
  it('carries the videos of the work a span stands for, before its items are read', () => {
    const video = { path: '/a.mp4', name: 'a.mp4', mediaType: 'video/mp4' };
    const rows = fromTurns(
      'a',
      [
        { kind: 'user', id: 'p', seq: 1, text: 'Go', state: 'complete' },
        {
          kind: 'work',
          id: 'w',
          seq: 2,
          through: 3,
          events: 2,
          unfinished: 0,
          videos: [video],
        } as TurnEntry,
      ],
      [],
    );
    expect(rows[1]).toMatchObject({ kind: 'collapsed', entries: [], videos: [video] });
  });
});
