import { describe, expect, it, vi } from 'vitest';
import { threadIndicatorState } from '../src/ThreadIndicator';
import { threadShape, type ThreadShape } from '../src/threadShape';
import type { Status } from '../src/types';

// A sleeping row's label formats its wake time with a new Intl.DateTimeFormat,
// tens of microseconds each, which the walks below over every state would pay
// a hundred thousand times. No shape reads the label.
vi.mock('../src/threadSleep', () => ({
  sleepLabel: () => 'Sleeping',
  formatWakeTime: () => 'Jan 1, 12:00 AM',
}));

type Props = Parameters<typeof threadIndicatorState>[0];

const statuses: Status[] = [
  'idle',
  'running',
  'waiting',
  'delegating',
  'failed',
  'disconnected',
  'killed',
];
const sleep = { until: '2099-01-01T00:00:00Z', reminder: 'Review', pending: false };

/** The shape the indicator draws for a row's props, by the same path the component takes. */
function shapeFor(props: Props, silent = false) {
  const state = threadIndicatorState(props);
  return threadShape({
    status: props.status,
    unread: props.unread,
    running: state.running && !silent,
    silent,
    sleeping: Boolean(state.sleeping),
    armed: state.armed,
    paused: state.paused,
    hasAlert: state.hasAlert,
    openTask: Boolean(state.openTask),
    review: state.review,
    subthreads: state.waiting || undefined,
    waits: state.waits,
  });
}

/** Every combination of the inputs the indicator's state depends on. */
function* everyState(): Generator<[Props, boolean]> {
  const flags = [false, true];
  for (const status of statuses)
    for (const unread of flags)
      for (const alerts of [0, 2])
        for (const draft of ['', 'Later'])
          for (const parent of [undefined, 'Owner'])
            for (const delegation of [undefined, 'working', 'result_ready', 'finished'] as const)
              for (const acknowledged of [undefined, 'd1'])
                for (const delegatedStatus of [undefined, 'working', 'blocked', 'ready'] as const)
                  for (const sleeping of [
                    undefined,
                    sleep,
                    { ...sleep, pending: true },
                    { ...sleep, tick: true },
                  ])
                    for (const persistent of [undefined, { tickSecs: 3600 }])
                      for (const [nudge, waitingOn] of [
                        [undefined, undefined],
                        [{ task: 'Open request' }, undefined],
                        [undefined, 'Waiting to merge PR #1'],
                        [{ task: 'Open request' }, 'Waiting to merge PR #1'],
                      ] as const)
                        for (const queuePaused of flags)
                          for (const silent of status === 'running' ? flags : [false])
                            yield [
                              {
                                status,
                                unread,
                                alerts,
                                draft,
                                parent,
                                delegation,
                                acknowledged,
                                delegatedStatus,
                                sleep: sleeping,
                                persistent,
                                nudge,
                                waitingOn,
                                queuePaused,
                              },
                              silent,
                            ];
}

describe('thread shape', () => {
  it.each<[string, Props, ThreadShape, boolean?]>([
    ['working', { status: 'running', unread: false }, 'arc'],
    ['working on a silent host', { status: 'running', unread: false }, 'dashed-ring', true],
    ['a question', { status: 'waiting', unread: false }, 'diamond'],
    ['undismissed alerts', { status: 'idle', unread: false, alerts: 1 }, 'diamond'],
    ['waiting on threads', { status: 'delegating', unread: false }, 'dashed-ring'],
    [
      'idle with subthreads at work',
      { status: 'idle', unread: false, delegatedStatus: 'working' },
      'dashed-ring',
    ],
    [
      'idle with a blocked subthread',
      { status: 'idle', unread: false, delegatedStatus: 'blocked' },
      'dashed-ring',
    ],
    [
      'a result awaiting review',
      { status: 'idle', unread: false, parent: 'Owner', delegation: 'result_ready' },
      'dashed-ring',
    ],
    ['sleeping', { status: 'idle', unread: false, sleep }, 'dashed-ring'],
    [
      'persistent and armed',
      {
        status: 'idle',
        unread: false,
        persistent: { tickSecs: 60 },
        sleep: { ...sleep, tick: true },
      },
      'dashed-ring',
    ],
    [
      'an open task',
      { status: 'idle', unread: false, nudge: { task: 'Open request' } },
      'dashed-ring',
    ],
    [
      'idle with a pull request to merge',
      { status: 'idle', unread: false, waitingOn: 'Waiting to merge PR #1' },
      'dashed-ring',
    ],
    ['unread', { status: 'idle', unread: true }, 'dot'],
    ['idle', { status: 'idle', unread: false }, 'ring'],
    ['an unsent draft', { status: 'idle', unread: false, draft: 'Later' }, 'ring'],
    ['stopped', { status: 'killed', unread: false }, 'square'],
    [
      'persistent and stopped',
      { status: 'idle', unread: false, persistent: { tickSecs: 60 }, queuePaused: true },
      'square',
    ],
    ['failed', { status: 'failed', unread: false }, 'square'],
    ['disconnected', { status: 'disconnected', unread: false }, 'square'],
  ])('draws %s as its shape', (_, props, shape, silent) => {
    expect(shapeFor(props, silent).shape).toBe(shape);
  });

  it('gives every state one shape, and each finer state the same shape every time', () => {
    const shapes = new Set<ThreadShape>(['arc', 'diamond', 'dashed-ring', 'dot', 'ring', 'square']);
    const byDetail = new Map<string, Set<ThreadShape>>();
    const seen = new Set<ThreadShape>();
    // One assertion at the end, not one for each of over a hundred thousand states.
    const strays: string[] = [];
    for (const [props, silent] of everyState()) {
      const { shape, detail } = shapeFor(props, silent);
      if (!shapes.has(shape)) strays.push(JSON.stringify([props, silent, shape]));
      seen.add(shape);
      byDetail.set(detail, (byDetail.get(detail) ?? new Set()).add(shape));
    }
    expect(strays).toEqual([]);
    expect(seen).toEqual(shapes);
    // Only plain idle has two shapes: a ring, and a dot once there is something unread.
    expect([...byDetail].filter(([, drawn]) => drawn.size > 1).map(([detail]) => detail)).toEqual([
      'idle',
    ]);
  });

  it('never lets unread change the shape of a state other than idle, and never hides it', () => {
    const wrong: string[] = [];
    for (const [props, silent] of everyState()) {
      if (!props.unread) continue;
      const unread = shapeFor(props, silent);
      const read = shapeFor({ ...props, unread: false }, silent);
      // An unsent draft shows only on a read thread, so unread alone moves that row to the dot.
      const shape = read.shape === 'ring' ? 'dot' : read.shape;
      if (
        unread.shape !== shape ||
        unread.unreadBadge !== (unread.shape !== 'dot' && unread.shape !== 'arc') ||
        read.unreadBadge !== false
      )
        wrong.push(JSON.stringify([props, silent, unread, read]));
    }
    expect(wrong).toEqual([]);
  });

  it('colours a failure as an error and a stop as quiet', () => {
    expect(shapeFor({ status: 'failed', unread: false }).tone).toBe('error');
    expect(shapeFor({ status: 'killed', unread: false }).tone).toBe('subtle');
    expect(shapeFor({ status: 'idle', unread: false, delegatedStatus: 'blocked' }).tone).toBe(
      'warning',
    );
  });
});
