// The window's work for one event from a linked host, with a heavy multi-host
// thread load: 1,137 threads, 765 of them remote replicas.
import { bench, describe } from 'vitest';
import { applyBatch, emptyPeers, emptyRows, peersOf, shownOf } from '../src/rows';
import { applyMetadataEvent } from '../src/state';
import type { Batch, Entry } from '../src/rows';
import type { RuntimeEvent, Thread } from '../src/types';

const LOCAL = 372;
const PEER = 765;

const thread = (id: string, position: number, host: string): Thread =>
  ({
    id,
    title: `Thread ${id}`,
    cwd: '/tmp',
    model: '',
    effort: '',
    window: 0,
    contextWindow: null,
    instructions: '',
    placement: position % 12 === 0 ? 'active' : 'retired',
    hold: '',
    position,
    draft: '',
    document: '',
    scroll: 0,
    status: 'idle',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
    host,
  }) as Thread;

const entries: Entry[] = Array.from({ length: LOCAL }, (_, n) => {
  const body = thread(`local-${n}`, n * 2, 'mac');
  return { tbl: 'threads', key: body.id, thread: body.id, seq: n + 1, row: { id: body.id, body } };
});
const rows = applyBatch(emptyRows, { entries, through: LOCAL } as Batch).rows;
const peerThreads = Array.from({ length: PEER }, (_, n) => thread(`peer-${n}`, n * 2 + 1, 'vm'));
const peers = peersOf(
  { threads: peerThreads, items: [], queued: [], alerts: {}, inboxPending: {} },
  'mac',
  emptyPeers,
);
const running = peerThreads[PEER - 1];

const streamed: RuntimeEvent = {
  kind: 'item',
  threadId: running.id,
  item: { id: 'reply', threadId: running.id, kind: 'assistant', state: 'running', text: 'Hel' },
} as RuntimeEvent;
const status: RuntimeEvent = {
  kind: 'status',
  threadId: running.id,
  status: 'running',
} as RuntimeEvent;
const renamed: RuntimeEvent = {
  kind: 'thread',
  threadId: running.id,
  thread: { ...running, title: 'Renamed' },
} as RuntimeEvent;

describe('one event from a linked host', () => {
  for (const [name, event] of [
    ['streamed text', streamed],
    ['status change', status],
    ['thread change', renamed],
  ] as const)
    bench(name, () => {
      const next = applyMetadataEvent(peers, event);
      shownOf(rows, next, {});
    });
});
