import type { Batch } from '../../rows';
import type { Thread } from '../../types';

const MINUTE = 60_000;
const ago = (minutes: number) => new Date(Date.now() - minutes * MINUTE).toISOString();
const later = (minutes: number) => new Date(Date.now() + minutes * MINUTE).toISOString();

/** The index of the thread the scene opens on: plain idle. */
const OPEN = 12;

/** One thread per state the sidebar draws, in the order of the six shapes. */
const states: [title: string, patch: Partial<Thread>, alerts?: number][] = [
  ['Working', { status: 'running' }],
  ['Working, with an unread reply', { status: 'running', unread: true }],
  ['Needs you: a question is open', { status: 'waiting' }],
  ['Needs you: an alert is not dismissed', {}, 2],
  ['Waiting on subthreads', { status: 'delegating' }],
  ['Subthread at work', { status: 'running', parent: 'state-4', delegation: 'working' }],
  ['Subthread awaiting review', { parent: 'state-4', delegation: 'result_ready' }],
  [
    'Sleeping until a set time',
    { sleep: { until: later(9 * 60), reminder: 'Check whether the PR merged', pending: false } },
  ],
  [
    'Persistent, armed',
    {
      persistent: { tickSecs: 3600 },
      sleep: { until: later(60), reminder: 'tick', pending: false, tick: true },
    },
  ],
  ['Idle with an open task', { nudge: { task: 'Port the CLI to TypeScript' } }],
  ['Idle with a pull request to merge', { waitingFor: { prs: [128] } }],
  ['Done since you last looked', { unread: true, lastUsedAt: ago(6) }],
  ['Idle', { lastUsedAt: ago(3 * 60) }],
  ['Idle since yesterday', { lastUsedAt: ago(26 * 60) }],
  ['Idle with an unsent draft', { draft: 'Later', lastUsedAt: ago(4 * 24 * 60) }],
  ['Stopped', { status: 'killed' }],
  ['Persistent, stopped', { persistent: { tickSecs: 3600 }, queuePaused: true }],
  ['Failed', { status: 'failed' }],
  ['Failed, unread', { status: 'failed', unread: true }],
  ['Disconnected', { status: 'disconnected' }],
];

/** The recorded sidebar with its threads replaced by one per state. */
export function stateScene<S extends { threads: Thread[]; alerts: Record<string, number> }>(
  rows: Batch,
  snapshot: S,
): { rows: Batch; snapshot: S; selected: string } {
  const [entry] = rows.entries;
  const [recorded] = snapshot.threads;
  // The open thread keeps the recorded id, so its reads have recorded answers.
  const idOf = (position: number) => (position === OPEN ? recorded.id : `state-${position}`);
  const threads = states.map(([title, patch], position): Thread => ({
    ...recorded,
    id: idOf(position),
    title,
    position,
    unread: false,
    lastUsedAt: ago(1),
    ...patch,
  }));
  return {
    rows: {
      ...rows,
      through: rows.through + threads.length,
      entries: threads.map((thread, position) => ({
        ...entry,
        seq: rows.through + position + 1,
        key: thread.id,
        thread: thread.id,
        row: { id: thread.id, body: thread },
      })),
    },
    snapshot: {
      ...snapshot,
      threads,
      alerts: Object.fromEntries(
        states.flatMap(([, , alerts], position) => (alerts ? [[idOf(position), alerts]] : [])),
      ),
    },
    selected: recorded.id,
  };
}
