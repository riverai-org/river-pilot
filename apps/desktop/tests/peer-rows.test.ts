import { expect, it } from 'vitest';
import { groupPeers, peerExcerpt, peerText, scriptName } from '../src/peerRows';
import type { Item } from '../src/types';

const base: Item = {
  id: 'base',
  threadId: 'parent',
  kind: 'peer',
  text: '',
  state: 'complete',
  from: 'worker',
};

const peer = (id: string, text: string, extra: Partial<Item> = {}): Item => ({
  ...base,
  id,
  text,
  ...extra,
});

const reply = 'Branch ada/x at 1234abc; all checks pass.';

it('merges identical results and a digest excerpting the same reply', () => {
  const rows = groupPeers([
    peer('completion:a:0', reply, { peer: { kind: 'result', requestId: 'a' } }),
    peer('completion:b:0', reply, { peer: { kind: 'result', requestId: 'b' } }),
    peer('digest', `Watched thread "Worker" (worker, warp "W") replied: ${reply}`, {
      peer: { kind: 'watch' },
    }),
  ]);
  expect(rows).toHaveLength(1);
  const row = rows[0];
  if (row.kind !== 'peers') throw new Error('expected a peer row');
  expect(row.items.map((item) => item.id)).toEqual(['completion:a:0', 'completion:b:0', 'digest']);
  expect(row.shown.id).toBe('completion:a:0');
});

it('merges a truncated digest with the result it excerpts and shows the superset', () => {
  const long = `${'x'.repeat(300)} and the rest of the reply`;
  const rows = groupPeers([
    peer('digest', `Watched thread "Worker" (worker) replied: ${'x'.repeat(300)}…`, {
      peer: { kind: 'watch' },
    }),
    peer('completion:a:0', long, { peer: { kind: 'result', requestId: 'a' } }),
  ]);
  expect(rows).toHaveLength(1);
  const row = rows[0];
  if (row.kind !== 'peers') throw new Error('expected a peer row');
  expect(row.shown.id).toBe('completion:a:0');
  expect(peerText(row.items[0])).toBe('x'.repeat(300));
});

it('keeps different senders, different text, and separated runs apart', () => {
  const rows = groupPeers([
    peer('a', reply, { from: 'worker' }),
    peer('b', reply, { from: 'other' }),
    peer('c', 'Something else entirely.', { from: 'worker' }),
    { ...base, id: 'd', kind: 'assistant', from: undefined, text: 'Noted.' },
    peer('e', reply, { from: 'worker' }),
  ]);
  expect(rows.map((row) => row.id)).toEqual(['a', 'b', 'c', 'd', 'e']);
  expect(rows.every((row) => row.kind !== 'peers' || row.items.length === 1)).toBe(true);
});

it('reads a digest whose title contains the separator and excerpts one line', () => {
  const digest = peer(
    'digest',
    'Watched thread "River Pilot: strip" (worker) notified the user: Ready:\n\nthe PR is up.',
    { peer: { kind: 'watch' } },
  );
  expect(peerText(digest)).toBe('Ready:\n\nthe PR is up.');
  expect(peerExcerpt(peerText(digest))).toBe('Ready: the PR is up.');
  expect(peerExcerpt('a'.repeat(100))).toBe(`${'a'.repeat(80)}…`);
});

it('names a script sender by its label and leaves thread ids to the thread reference', () => {
  expect(scriptName('script:disk-alerts')).toBe('Script disk-alerts');
  expect(scriptName('script')).toBe('Script');
  expect(scriptName('0b5f4c1e-9a7d-4a43-8d0e-3c1b2a9f6e10')).toBeUndefined();
  expect(scriptName('scripted')).toBeUndefined();
});
