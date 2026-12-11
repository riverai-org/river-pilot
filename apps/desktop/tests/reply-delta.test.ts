import { expect, it } from 'vitest';
import { applyReplyDelta, type ReplyDeltaWire } from '../src/replyDelta';

interface Page {
  prs: { id: string; title: string }[];
  threads: { id: string; title: string }[];
  nextCursor: string | null;
}

it('strips token/delta on whole replies and reconstructs empty, row-edit, reorder, and scalar deltas', () => {
  const first = applyReplyDelta<Page>(undefined, {
    prs: [
      { id: 'pr-1', title: 'One' },
      { id: 'pr-2', title: 'Two' },
    ],
    threads: [{ id: 't-1', title: 'Alpha' }],
    nextCursor: '2026-12-10T00:00:00Z\x1fpr-2',
    token: 'tok-1',
  });
  expect(first).toEqual({
    token: 'tok-1',
    value: {
      prs: [
        { id: 'pr-1', title: 'One' },
        { id: 'pr-2', title: 'Two' },
      ],
      threads: [{ id: 't-1', title: 'Alpha' }],
      nextCursor: '2026-12-10T00:00:00Z\x1fpr-2',
    },
  });

  // Unchanged delta keeps the exact copy with the same token.
  const same = applyReplyDelta(first!.value, { delta: true, token: 'tok-1', changes: {} });
  expect(same).toEqual(first);

  // Row edit without order change updates the row in place.
  const edited = applyReplyDelta(same!.value, {
    delta: true,
    token: 'tok-2',
    changes: {
      prs: { key: 'id', rows: [{ id: 'pr-2', title: 'Two (merged)' }] },
    },
  });
  expect(edited!.value.prs).toEqual([
    { id: 'pr-1', title: 'One' },
    { id: 'pr-2', title: 'Two (merged)' },
  ]);
  expect(edited!.token).toBe('tok-2');

  // Reorder + removal + scalar nextCursor transition to null.
  const reordered = applyReplyDelta(edited!.value, {
    delta: true,
    token: 'tok-3',
    changes: {
      prs: {
        key: 'id',
        rows: [{ id: 'pr-3', title: 'Three' }],
        order: ['pr-3', 'pr-2'],
      },
      nextCursor: { value: null },
    },
  });
  expect(reordered).toEqual({
    token: 'tok-3',
    value: {
      prs: [
        { id: 'pr-3', title: 'Three' },
        { id: 'pr-2', title: 'Two (merged)' },
      ],
      threads: [{ id: 't-1', title: 'Alpha' }],
      nextCursor: null,
    },
  });

  // A delta without a held base signals the caller to refetch without `since`.
  const noBase: ReplyDeltaWire<Page> = { delta: true, token: 'tok-3', changes: {} };
  expect(applyReplyDelta(undefined, noBase)).toBeUndefined();

  // Prototype-polluting section names are ignored safely.
  const protoWire = JSON.parse(
    '{"delta":true,"token":"tok-4","changes":{"__proto__":{"value":{"polluted":true}},"constructor":{"value":{}}}}',
  ) as ReplyDeltaWire<Page>;
  const safe = applyReplyDelta(reordered!.value, protoWire);
  expect(safe!.value).toEqual(reordered!.value);
  expect(({} as { polluted?: unknown }).polluted).toBeUndefined();
});
