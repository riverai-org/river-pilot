import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { setHostsForTest } from '../src/hosts';
import { followPrIndex, type PrIndex } from '../src/prIndex';
import { type Batch, rowsStore, SETTLE_MAX_MS } from '../src/rows';
import type { RuntimeEvent } from '../src/types';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', () => ({ workflow: vi.fn(), backend: vi.fn() }));

/**
 * What a host sent, written by `core/src/pr_index_fixture_tests.rs`: the rows
 * a window bootstraps from, `pr_index` then, the batch its tail sends for
 * writes to PRs and threads, and `pr_index` after them; then a batch cut
 * between a PR's row and its thread's, and `pr_index` after both.
 */
const fixture = JSON.parse(
  readFileSync(new URL('./fixtures/pr-index-rows.json', import.meta.url), 'utf8'),
) as {
  bootstrap: Batch;
  before: PrIndex;
  batch: Batch;
  after: PrIndex;
  split: [Batch, Batch];
  afterSplit: PrIndex;
};

const reads = () =>
  vi.mocked(workflow).mock.calls.filter(([, operation]) => operation === 'pr_index').length;
const byId = (threads: PrIndex['threads']) => [...threads].sort((a, b) => a.id.localeCompare(b.id));
let host: PrIndex;

beforeEach(() => {
  vi.useFakeTimers();
  setHostsForTest({ self: { id: 'mac', name: 'mac' }, hosts: [] });
  host = fixture.before;
  vi.mocked(workflow).mockImplementation(async () => host);
});

afterEach(() => {
  vi.mocked(workflow).mockReset();
  setHostsForTest({});
  vi.useRealTimers();
});

it('follows a batch to what the host would send, without reading the index again', async () => {
  rowsStore.reset(fixture.bootstrap);
  const shown: PrIndex[] = [];
  const stop = followPrIndex((index) => shown.push(index), vi.fn());
  await vi.advanceTimersByTimeAsync(0);
  expect(shown.at(-1)).toEqual(fixture.before);
  expect(reads()).toBe(1);

  host = fixture.after;
  rowsStore.apply(fixture.batch);
  await vi.advanceTimersByTimeAsync(2 * SETTLE_MAX_MS);
  expect(reads()).toBe(1);
  expect(shown.at(-1)!.prs).toEqual(fixture.after.prs);
  expect(byId(shown.at(-1)!.threads)).toEqual(byId(fixture.after.threads));
  stop();
});

it('reads the index again when every row is replaced', async () => {
  rowsStore.reset(fixture.bootstrap);
  const shown: PrIndex[] = [];
  const stop = followPrIndex((index) => shown.push(index), vi.fn());
  await vi.advanceTimersByTimeAsync(0);
  expect(reads()).toBe(1);

  host = fixture.after;
  rowsStore.reset(fixture.batch);
  await vi.advanceTimersByTimeAsync(2 * SETTLE_MAX_MS);
  expect(reads()).toBe(2);
  expect(shown.at(-1)).toEqual(fixture.after);
  stop();
});

it('reads once more when rows arrive while a read is in flight', async () => {
  rowsStore.reset(fixture.bootstrap);
  let answer!: (index: PrIndex) => void;
  vi.mocked(workflow).mockImplementationOnce(() => new Promise((done) => (answer = done)));
  const shown: PrIndex[] = [];
  const stop = followPrIndex((index) => shown.push(index), vi.fn());
  await vi.advanceTimersByTimeAsync(0);
  host = fixture.after;
  rowsStore.apply(fixture.batch);
  answer(fixture.before);
  await vi.advanceTimersByTimeAsync(2 * SETTLE_MAX_MS);
  expect(reads()).toBe(2);
  expect(shown.at(-1)).toEqual(fixture.after);
  stop();
});

it("follows a peer's thread events for the titles a hub's index lists, without a read", async () => {
  rowsStore.reset(fixture.bootstrap);
  const peers = [
    { id: 'peer-kept', title: 'Old' },
    { id: 'peer-gone', title: 'Gone' },
  ];
  host = { ...fixture.before, threads: [...fixture.before.threads, ...peers] };
  const shown: PrIndex[] = [];
  const stop = followPrIndex((index) => shown.push(index), vi.fn());
  await vi.advanceTimersByTimeAsync(0);

  const thread = { id: 'peer-kept', title: 'Renamed' };
  rowsStore.peer({
    threadId: 'peer-kept',
    event: { kind: 'thread', threadId: 'peer-kept', thread } as RuntimeEvent,
  });
  rowsStore.peer({
    threadId: 'peer-gone',
    event: { kind: 'threadDeleted', threadId: 'peer-gone', deleted: true } as RuntimeEvent,
  });
  rowsStore.apply(fixture.batch);
  await vi.advanceTimersByTimeAsync(2 * SETTLE_MAX_MS);
  expect(reads()).toBe(1);
  expect(byId(shown.at(-1)!.threads)).toEqual(
    byId([...fixture.after.threads, { id: 'peer-kept', title: 'Renamed' }]),
  );
  stop();
});

it('keeps the newer check and reads again when a batch read before the index arrives after it', async () => {
  rowsStore.reset(fixture.bootstrap);
  host = fixture.after;
  const shown: PrIndex[] = [];
  const stop = followPrIndex((index) => shown.push(index), vi.fn());
  await vi.advanceTimersByTimeAsync(0);
  expect(reads()).toBe(1);

  const [newer] = fixture.after.prs;
  const older = fixture.before.prs.find((pr) => pr.id === newer.id)!;
  expect(older.lastCheckedAt! < newer.lastCheckedAt!).toBe(true);
  const seq = fixture.batch.through + 1;
  rowsStore.apply({
    entries: [{ tbl: 'prs', key: older.id, thread: older.threadId, seq, row: { body: older } }],
    through: seq,
  });
  await vi.advanceTimersByTimeAsync(2 * SETTLE_MAX_MS);
  expect(reads()).toBe(2);
  for (const index of shown) expect(index.prs[0]).toEqual(newer);
  stop();
});

it("shows a PR whose row arrives a batch ahead of its thread's, once the thread arrives", async () => {
  rowsStore.reset(fixture.bootstrap);
  const shown: PrIndex[] = [];
  const stop = followPrIndex((index) => shown.push(index), vi.fn());
  await vi.advanceTimersByTimeAsync(0);
  rowsStore.apply(fixture.batch);
  await vi.advanceTimersByTimeAsync(2 * SETTLE_MAX_MS);

  const [pr, thread] = fixture.split;
  rowsStore.apply(pr);
  await vi.advanceTimersByTimeAsync(2 * SETTLE_MAX_MS);
  expect(shown.at(-1)!.prs).toEqual(fixture.after.prs);
  rowsStore.apply(thread);
  await vi.advanceTimersByTimeAsync(2 * SETTLE_MAX_MS);
  expect(shown.at(-1)!.prs).toEqual(fixture.afterSplit.prs);
  expect(byId(shown.at(-1)!.threads)).toEqual(byId(fixture.afterSplit.threads));
  expect(reads()).toBe(1);
  stop();
});

it('reads again at the next PR row after a read failed, and shows nothing from the copy it held', async () => {
  rowsStore.reset(fixture.bootstrap);
  const shown: PrIndex[] = [];
  const fail = vi.fn();
  const stop = followPrIndex((index) => shown.push(index), fail);
  await vi.advanceTimersByTimeAsync(0);

  vi.mocked(workflow).mockRejectedValueOnce(new Error('PR index unavailable'));
  rowsStore.invalidate();
  await vi.advanceTimersByTimeAsync(2 * SETTLE_MAX_MS);
  expect(reads()).toBe(2);
  expect(fail).toHaveBeenCalledTimes(1);
  const before = shown.length;

  host = fixture.after;
  rowsStore.apply(fixture.batch);
  await vi.advanceTimersByTimeAsync(2 * SETTLE_MAX_MS);
  expect(reads()).toBe(3);
  expect(shown.slice(before)).toEqual([fixture.after]);
  stop();
});
