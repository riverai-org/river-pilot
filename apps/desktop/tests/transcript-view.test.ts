import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import {
  collapseUpdates,
  fromTurns,
  isUpdate,
  type CollapsedSpan,
  type TranscriptEntry,
} from '../src/transcriptView';
import { groupWork } from '../src/WorkBlock';
import { groupPeers } from '../src/peerRows';
import type { Item } from '../src/types';

let seq = 0;
function item(overrides: Partial<Item> & Pick<Item, 'kind'>): Item {
  seq++;
  return {
    id: `item-${seq}`,
    threadId: 'thread',
    seq,
    state: 'complete',
    text: `text ${seq}`,
    at: new Date(1_700_000_000_000 + seq * 10_000).toISOString(),
    ...overrides,
  };
}

const collapse = (items: Item[], busy = false) =>
  collapseUpdates(groupPeers(groupWork(items, busy)), busy);
const flatten = (rows: (TranscriptEntry | CollapsedSpan)[]): Item[] =>
  rows.flatMap((row) =>
    row.kind === 'collapsed'
      ? flatten(row.entries)
      : row.kind === 'work' || row.kind === 'peers'
        ? row.items
        : [row],
  );

const screenshot: Item[] = JSON.parse(
  readFileSync(new URL('./fixtures/updates-order.json', import.meta.url), 'utf8'),
).map((entry: Partial<Item>, index: number) => ({
  threadId: 'thread',
  state: 'complete',
  text: '',
  seq: index + 1,
  ...entry,
}));

describe('transcript spans', () => {
  it.each([true, false])('preserves the reported screenshot sequence (busy=%s)', (busy) => {
    const rows = collapse(screenshot, busy);
    expect(flatten(rows)).toEqual(screenshot);
    expect(rows.map((row) => row.id)).toEqual([
      'collapsed-work-first',
      'prose-a',
      'collapsed-digest-first',
      'prose-b',
      'prose-c',
      'collapsed-work-second',
      'prose-d',
      'prose-e',
      'collapsed-notify',
    ]);
    const spans = rows.filter((row) => row.kind === 'collapsed');
    expect(
      spans.every((span) => flatten(span.entries).every((item) => item.kind !== 'assistant')),
    ).toBe(true);
    expect(spans.filter((span) => span.active).map((span) => span.id)).toEqual([
      'collapsed-notify',
    ]);
    expect(rows.find((row) => row.id === 'prose-e')).toBe(screenshot[8]);
    const settled = screenshot.map((item) => ({ ...item, state: 'complete' as const }));
    expect(flatten(collapse(settled))).toEqual(settled);
    expect(collapse(settled).some((row) => row.kind === 'collapsed' && row.active)).toBe(false);
  });

  it('folds only explicit background prose and machinery between visible replies', () => {
    const items = [
      item({ kind: 'user', text: 'Run the deploy' }),
      item({ kind: 'reasoning' }),
      item({ kind: 'tool', tool: { name: 'bash', arguments: {} } }),
      item({ kind: 'assistant', display: 'background', text: 'Checking the queue.' }),
      item({ kind: 'peer', from: 'other' }),
      item({ kind: 'user', scheduled: true }),
      item({ kind: 'assistant', notification: true, text: 'Deployment finished.' }),
      item({ kind: 'tool', tool: { name: 'read_thread', arguments: {} } }),
      item({ kind: 'assistant', display: 'reply', text: 'All done.' }),
    ];
    const rows = collapse(items);
    expect(flatten(rows)).toEqual(items);
    expect(rows.map((row) => row.kind)).toEqual([
      'user',
      'collapsed',
      'assistant',
      'collapsed',
      'assistant',
    ]);
    expect(rows[1]).toMatchObject({
      events: 5,
      startAt: items[1].at,
      endAt: items[5].at,
      active: false,
    });
    expect(rows[3]).toMatchObject({ events: 1, lastTool: 'read_thread', active: false });
  });

  it('keeps outgoing peer reply controls even without visible text', () => {
    const toPeer = item({ kind: 'assistant', to: 'caller', text: '\u2063' });
    expect(collapse([toPeer])).toEqual([toPeer]);
    expect(fromTurns('thread', [toPeer], [])).toMatchObject([toPeer]);
  });

  it('drops only text-only invisible replies, not real content or structured actions', () => {
    const before = item({ kind: 'tool' });
    const blank = item({ kind: 'assistant', text: ' \u2063\u200b\u200d\ufe0f\n' });
    const after = item({ kind: 'tool' });
    const reply = item({ kind: 'assistant', text: '你好 👩‍💻' });
    const file = item({
      kind: 'assistant',
      text: '',
      attachments: [{ name: 'report.pdf', path: '/report.pdf', mediaType: 'application/pdf' }],
    });
    const action = item({
      kind: 'assistant',
      text: '',
      needs: [{ kind: 'decision', title: 'Review', url: 'thread:thread' }],
    });
    const rows = collapse([before, blank, after, reply, file, action]);
    expect(rows).toMatchObject([{ kind: 'collapsed', events: 2 }, reply, file, action]);
    expect(flatten(rows)).toEqual([before, after, reply, file, action]);
  });

  it('counts one tool across a burst of hidden thoughts without losing timing or items', () => {
    const call = item({ kind: 'tool', tool: { name: 'bash', arguments: {} } });
    const hidden = Array.from({ length: 5391 }, (_, index) =>
      item({ kind: 'reasoning', text: index % 2 ? '' : ' \n' }),
    );
    const open = item({ kind: 'reasoning', text: '', state: 'running' });
    const items = [call, ...hidden, open];
    const rows = collapse(items);
    expect(rows).toHaveLength(1);
    expect((rows[0] as CollapsedSpan).events).toBe(1);
    expect(rows[0]).toMatchObject({
      active: true,
      startAt: call.at,
      endAt: open.at,
      lastTool: 'bash',
    });
    expect(flatten(rows).map((entry) => entry.id)).toEqual(items.map((entry) => entry.id));
  });

  it('keeps a timed hidden span and counts a summary when text arrives', () => {
    const hidden = item({ kind: 'reasoning', text: '' });
    const pending = item({ kind: 'reasoning', text: '  ', state: 'pending' });
    expect(collapse([hidden, pending])).toMatchObject([
      { events: 0, active: true, startAt: hidden.at, endAt: pending.at },
    ]);
    expect(collapse([hidden], true)).toMatchObject([{ events: 0, active: true }]);
    expect(collapse([hidden])).toMatchObject([{ events: 0, active: false }]);
    expect(collapse([hidden, { ...pending, text: 'A summary' }])).toMatchObject([
      { events: 1, active: true },
    ]);
  });

  it('keeps calls after the reply that issued them without mutating the grouped entries', () => {
    const reply = item({ kind: 'assistant', reply: true });
    const call = item({
      kind: 'tool',
      state: 'running',
      tool: { name: 'pr_status', arguments: {} },
    });
    const entries = groupWork([reply, call], true);
    const grouped = structuredClone(entries);
    const rows = collapseUpdates(entries, true);
    expect(entries).toEqual(grouped);
    expect(rows).toHaveLength(2);
    expect(rows[0]).toBe(reply);
    expect(rows[1]).toMatchObject({
      kind: 'collapsed',
      events: 1,
      active: true,
      lastTool: 'pr_status',
    });
    expect(collapse([reply, { ...call, state: 'complete' }])[1]).toMatchObject({ active: false });
  });

  it.each([{}, { reply: true }, { notification: true }, { display: 'reply' as const }])(
    'keeps unmarked live prose visible before later digests and a running call after %j',
    (marked) => {
      const earlier = item({ kind: 'assistant', ...marked });
      const prose = item({ kind: 'assistant' });
      const digests = Array.from({ length: 3 }, () =>
        item({ kind: 'peer', from: 'worker', peer: { kind: 'watch' }, text: 'Same digest' }),
      );
      const call = item({ kind: 'tool', state: 'running' });
      const items = [earlier, prose, ...digests, call];
      const rows = collapse(items, true);
      expect(flatten(rows)).toEqual(items);
      expect(rows.slice(0, 2)).toEqual([earlier, prose]);
      expect(rows[2]).toMatchObject({
        kind: 'collapsed',
        events: 4,
        active: true,
        entries: [
          { kind: 'peers', items: digests },
          { kind: 'work', items: [call] },
        ],
      });
    },
  );

  it('never absorbs earlier prose when a second reply streams or completes', () => {
    const first = item({ kind: 'assistant' });
    const call = item({ kind: 'tool' });
    const latest = item({ kind: 'assistant', state: 'running' });
    const rows = collapse([first, call, latest], true);
    expect(rows.map((row) => row.kind)).toEqual(['assistant', 'collapsed', 'assistant']);
    expect(rows[0]).toBe(first);
    expect(rows[1]).toMatchObject({ events: 1, active: false });
    expect(rows[2]).toBe(latest);
    const reply = { ...latest, state: 'complete' as const, reply: true };
    expect(collapse([first, call, reply])).toEqual([rows[0], rows[1], reply]);
  });

  it.each([{ reply: true }, { notification: true }])(
    'keeps marked replies in place before explicitly background narration: %j',
    (marked) => {
      const reply = item({ kind: 'assistant', ...marked });
      const progress = item({ kind: 'assistant', display: 'background' });
      const call = item({ kind: 'tool' });
      const rows = collapse([reply, progress, call]);
      expect(rows[0]).toBe(reply);
      expect(rows[1]).toMatchObject({
        events: 2,
        entries: [progress, { kind: 'work', items: [call] }],
      });
      const nextReply = item({ kind: 'assistant', reply: true });
      const next = collapse([reply, progress, call, nextReply]);
      expect(next.map((row) => row.id)).toEqual([...rows.map((row) => row.id), nextReply.id]);
      expect(flatten(next)).toEqual([reply, progress, call, nextReply]);
    },
  );

  it('never groups digests across a reply or an intervening sender', () => {
    const peer = (from = 'worker') => item({ kind: 'peer', from, text: 'Same digest' });
    const before = peer();
    const reply = item({ kind: 'assistant' });
    const after = [peer(), peer('other'), peer(), peer()];
    const rows = collapse([before, reply, ...after]);
    expect(flatten(rows)).toEqual([before, reply, ...after]);
    expect(rows.map((row) => row.kind)).toEqual(['collapsed', 'assistant', 'collapsed']);
    expect(rows[0]).toMatchObject({ events: 1 });
    expect(rows[1]).toBe(reply);
    expect(rows[2]).toMatchObject({ events: 4 });
  });

  it('keeps existing span keys and membership when later replies and calls arrive', () => {
    const first = item({ kind: 'assistant' });
    const call = item({ kind: 'tool' });
    const latest = item({ kind: 'assistant', reply: true });
    const laterCall = item({ kind: 'tool' });
    const before = collapse([first, call], true);
    const after = collapse([first, call, latest, laterCall], true);
    expect(after[0]).toBe(first);
    expect(after[1]).toMatchObject({ id: before[1].id, active: false, events: 1 });
    expect(flatten([after[1]])).toEqual(flatten([before[1]]));
    expect(after[2]).toBe(latest);
    expect(after[3]).toMatchObject({ id: `collapsed-${laterCall.id}`, active: true });
  });

  it.each([true, false])('renders only a span when the turn has no prose (busy=%s)', (busy) => {
    const events = [item({ kind: 'peer' }), item({ kind: 'tool' })];
    expect(collapse(events, busy)).toMatchObject([{ kind: 'collapsed', events: 2, active: busy }]);
  });

  it.each([{}, { from: 'caller' }, { answerTo: 'question' }])(
    'starts a new turn at a user/request input without moving either reply: %j',
    (input) => {
      const first = item({ kind: 'assistant' });
      const late = item({ kind: 'tool' });
      const user = item({ kind: 'user', ...input });
      const next = item({ kind: 'assistant' });
      const tool = item({ kind: 'tool' });
      const items = [first, late, user, next, tool];
      const rows = collapse(items, true);
      expect(flatten(rows)).toEqual(items);
      expect(rows[0]).toBe(first);
      expect(rows[1]).toMatchObject({ kind: 'collapsed', events: 1, active: false });
      expect(rows.at(-2)).toBe(next);
      expect(rows.at(-1)).toMatchObject({ kind: 'collapsed', active: true });
    },
  );

  it('keeps scheduled and interrupted prompts between their neighboring replies', () => {
    const first = item({ kind: 'assistant', reply: true });
    const tick = item({ kind: 'user', scheduled: true });
    const notice = item({ kind: 'assistant', notification: true });
    const resumed = item({ kind: 'user', interruptedAt: '2026-01-01T00:00:00Z' });
    const latest = item({ kind: 'assistant', reply: true });
    const error = item({ kind: 'error' });
    const items = [first, tick, notice, resumed, latest, error];
    const rows = collapse(items);
    expect(flatten(rows)).toEqual(items);
    expect(rows.map((row) => row.kind)).toEqual([
      'assistant',
      'collapsed',
      'assistant',
      'collapsed',
      'assistant',
      'error',
    ]);
  });

  it('shows one active tail span per turn, retaining pending calls across a new user input', () => {
    const call = item({ kind: 'tool', state: 'running', tool: { name: 'bash', arguments: {} } });
    const reply = item({ kind: 'assistant' });
    const tail = item({ kind: 'tool', state: 'running' });
    const rows = collapse([call, reply, tail], true);
    expect(rows[0]).toMatchObject({ active: false });
    expect(rows[2]).toMatchObject({ active: true });
    const followed = collapse([call, item({ kind: 'user', text: 'More' })], true);
    expect(followed[0]).toMatchObject({ active: true, lastTool: 'bash' });
    expect(collapse([{ ...call, state: 'complete' }])[0]).toMatchObject({ active: false });
  });

  it('keeps a created plan in view as its card and folds one running, failed or inherited', () => {
    const output = JSON.stringify({ id: 'plan', title: 'Plan', summary: 'Steps' });
    const plan = item({ kind: 'tool', tool: { name: 'create_plan', arguments: {}, output } });
    const rows = collapse([
      item({ kind: 'user' }),
      item({ kind: 'reasoning' }),
      plan,
      item({ kind: 'tool' }),
    ]);
    expect(rows.map((row) => row.kind)).toEqual(['user', 'collapsed', 'tool', 'collapsed']);
    expect(rows[2]).toBe(plan);
    for (const folded of [
      { ...plan, state: 'running' as const },
      { ...plan, tool: { ...plan.tool!, output: 'Failed to save plan' } },
      { ...plan, originThreadId: 'source' },
    ])
      expect(collapse([folded]).map((row) => row.kind)).toEqual(['collapsed']);
  });

  it('uses display priority for prose and keeps control items visible', () => {
    expect(isUpdate(item({ kind: 'user', answerTo: 'question' }))).toBe(true);
    expect(isUpdate(item({ kind: 'user', from: 'peer', answerTo: 'q' }))).toBe(true);
    expect(isUpdate(item({ kind: 'user', from: 'peer' }))).toBe(false);
    expect(isUpdate(item({ kind: 'user', interruptedAt: '2026-01-01T00:00:00Z' }))).toBe(false);
    expect(isUpdate(item({ kind: 'peer', from: 'other' }))).toBe(false);
    for (const kind of ['question', 'approval', 'error', 'system', 'assistant'] as const)
      expect(isUpdate(item({ kind }))).toBe(true);
    expect(isUpdate(item({ kind: 'assistant', display: 'reply' }))).toBe(true);
    expect(isUpdate(item({ kind: 'assistant', display: 'background' }))).toBe(false);
    expect(isUpdate(item({ kind: 'compaction' }))).toBe(false);
  });
});
