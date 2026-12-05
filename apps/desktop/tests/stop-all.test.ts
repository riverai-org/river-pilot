import { expect, it } from 'vitest';
import { LinkError } from '../src/linkError';
import { resumeAllResult, STOP_ALL_UNREACHED, stopAllPlan, stopAllThreads } from '../src/stopAll';
import type { QueuedMessage, Thread } from '../src/types';

const thread = (overrides: Partial<Thread> = {}) =>
  ({
    id: 't1',
    title: 'Fix rounding',
    status: 'idle',
    placement: 'active',
    ...overrides,
  }) as Thread;

const message = (threadId: string, id = 'm1', state: QueuedMessage['state'] = 'queued') =>
  ({ id, threadId, prompt: 'Next', skills: [], attachments: [], state }) as QueuedMessage;

it('has nothing to stop when no turn runs and no message waits', () => {
  expect(stopAllPlan([thread()], [])).toBeNull();
});

it('stops an idle thread whose message a drain holds', () => {
  // Idle, its queue not paused, a message waiting: it starts once the drain
  // ends or River Pilot restarts, so Stop All must reach the backend to hold it.
  expect(stopAllPlan([thread()], [message('t1')])).toEqual([
    '1 queued message waits until resumed',
  ]);
  expect(stopAllPlan([thread()], [message('t1'), message('t1', 'm2')])).toEqual([
    '2 queued messages wait until resumed',
  ]);
});

it('counts a message being sent, as the daemon does, but not one being edited', () => {
  expect(stopAllPlan([thread()], [message('t1', 'm1', 'sending')])).toEqual([
    '1 queued message waits until resumed',
  ]);
  // The daemon's Stop All holds nothing for a message being edited.
  expect(stopAllPlan([thread()], [message('t1', 'm1', 'editing')])).toBeNull();
  expect(
    stopAllPlan(
      [thread(), thread({ id: 't2', title: 'Draft' })],
      [message('t1'), message('t2', 'm2', 'editing')],
    ),
  ).toEqual(['1 queued message waits until resumed']);
});

it('leaves out messages on a paused queue, and retired or moved threads', () => {
  expect(stopAllPlan([thread({ queuePaused: true })], [message('t1')])).toBeNull();
  expect(stopAllPlan([thread({ placement: 'retired' })], [message('t1')])).toBeNull();
  expect(
    stopAllPlan([thread({ movedTo: { host: 'h', name: 'Desktop', at: '' } })], [message('t1')]),
  ).toBeNull();
});

it('still names running turns, ticks and threads that act for the user', () => {
  expect(
    stopAllPlan(
      [
        thread({ status: 'running', delegate: true }),
        thread({ id: 't2', title: 'Watch', persistent: { tickSecs: 60 } }),
      ],
      [message('t1')],
    ),
  ).toEqual([
    '1 running turn will be interrupted',
    '1 persistent thread will stop ticking until resumed',
    '1 thread that act for you (Fix rounding) is included',
    '1 queued message waits until resumed',
  ]);
});

const reported = (stopped: number, paused: number, failures: string[] = []) => ({
  stopped,
  paused,
  failures,
});

it('asks the daemon even when the window sees nothing, without a confirmation', async () => {
  // An idle thread's pending peer events are the daemon's to hold; the
  // window cannot see them.
  const asked: string[][] = [];
  let stops = 0;
  const message = await stopAllThreads(
    null,
    async (lines) => {
      asked.push(lines);
      return true;
    },
    async () => {
      stops += 1;
      return reported(0, 1);
    },
    () => () => {},
  );
  expect(stops).toBe(1);
  expect(asked).toEqual([]);
  expect(message).toBe('Stopped 1 thread · River Pilot ▸ Resume Stopped Threads brings them back');
});

it('says nothing is running only when the daemon stopped and paused nothing', async () => {
  const message = await stopAllThreads(
    null,
    async () => true,
    async () => reported(0, 0),
    () => () => {},
  );
  expect(message).toBe('Nothing is running');
});

it('does not say nothing is running when a host was not reached', async () => {
  // A linked host that is away adds a failure, never a count: its threads
  // may still be running.
  const message = await stopAllThreads(
    null,
    async () => true,
    async () => reported(0, 0, ['host-b: host-b is offline']),
    () => () => {},
  );
  expect(message).toBe('Couldn’t confirm Stop All · 1 error: host-b: host-b is offline');
});

it('confirms what the window sees first, and a cancel stops nothing', async () => {
  let stops = 0;
  const stop = async () => {
    stops += 1;
    return reported(2, 1, ['host-b unreachable']);
  };
  const lines = ['2 running turns will be interrupted'];
  let pendings = 0;
  const pending = () => {
    pendings += 1;
    return () => {};
  };
  expect(await stopAllThreads(lines, async () => false, stop, pending)).toBeNull();
  expect(pendings).toBe(0);
  expect(stops).toBe(0);
  const asked: string[][] = [];
  const message = await stopAllThreads(
    lines,
    async (shown) => {
      asked.push(shown);
      return true;
    },
    stop,
    pending,
  );
  expect(asked).toEqual([lines]);
  expect(stops).toBe(1);
  expect(message).toBe(
    'Stopped 3 threads · River Pilot ▸ Resume Stopped Threads brings them back · 1 error: host-b unreachable',
  );
});

it('shows the stop under way at once, until the daemon answers or fails', async () => {
  // The daemon reaches linked hosts too, so its answer can take a while.
  const events: string[] = [];
  let answer: (result: { stopped: number; paused: number; failures: string[] }) => void = () => {};
  const pending = () => {
    events.push('pending');
    return () => events.push('settled');
  };
  const stopping = stopAllThreads(
    null,
    async () => true,
    () => new Promise((resolve) => (answer = resolve)),
    pending,
  );
  await Promise.resolve();
  expect(events).toEqual(['pending']);
  answer(reported(1, 0));
  expect(await stopping).toBe('Stopped 1 thread · River Pilot ▸ Resume Stopped Threads brings them back');
  expect(events).toEqual(['pending', 'settled']);

  events.length = 0;
  const failing = stopAllThreads(
    ['1 running turn will be interrupted'],
    async () => true,
    async () => {
      throw new Error('the daemon is gone');
    },
    pending,
  );
  await expect(failing).rejects.toThrow('the daemon is gone');
  expect(events).toEqual(['pending', 'settled']);
});

it('labels every Stop All failure an error, a thread it stopped otherwise than asked too', async () => {
  // The daemon counts a thread it had to kill as stopped, and says why.
  const message = await stopAllThreads(
    null,
    async () => true,
    async () => reported(1, 0, ['t-1: the session did not stop in time; it was killed']),
    () => () => {},
  );
  expect(message).toBe(
    'Stopped 1 thread · River Pilot ▸ Resume Stopped Threads brings them back · 1 error: t-1: the session did not stop in time; it was killed',
  );
});

it('says nothing was stopped by Stop All only when Resume All resumed nothing and reported no error', () => {
  expect(resumeAllResult({ resumed: 0, failures: [] })).toBe('Nothing was stopped by Stop All');
  // A host away may still hold stopped threads, and a thread Resume All
  // could not resume keeps its marks.
  expect(resumeAllResult({ resumed: 0, failures: ['host-b: host-b is offline'] })).toBe(
    'Couldn’t confirm Resume All · 1 error: host-b: host-b is offline',
  );
  expect(
    resumeAllResult({
      resumed: 2,
      failures: ['t-1: its lease is held elsewhere', 'host-b: offline'],
    }),
  ).toBe('Resumed 2 threads · 2 errors: t-1: its lease is held elsewhere; host-b: offline');
  expect(resumeAllResult({ resumed: 1, failures: [] })).toBe('Resumed 1 thread');
});

it('ends with a result line when the link to the daemon drops', async () => {
  const pendings: string[] = [];
  const message = await stopAllThreads(
    null,
    async () => true,
    async () => {
      throw new LinkError('[link] the host is offline');
    },
    () => {
      pendings.push('shown');
      return () => pendings.push('ended');
    },
  );
  expect(message).toBe(STOP_ALL_UNREACHED);
  expect(pendings).toEqual(['shown', 'ended']);
});

it('asks once, and ends with the result line, when the daemon answers Stop All may have run', async () => {
  // A handler that fails partway every time (`link::serve::may_have_run`);
  // bounded only so a Stop All that asks again fails here rather than
  // asking for good.
  let stops = 0;
  const message = await stopAllThreads(
    null,
    async () => true,
    async () => {
      stops += 1;
      if (stops > 50) return { stopped: 0, paused: 0, failures: [] };
      throw 'act failed inside the daemon and may have run in part; treat it as a call that may have run before the link dropped';
    },
    () => () => {},
  );
  expect(stops).toBe(1);
  expect(message).toBe(STOP_ALL_UNREACHED);
});

it('leaves any other failure of Stop All to its caller', async () => {
  await expect(
    stopAllThreads(
      null,
      async () => true,
      async () => {
        throw new Error('the daemon refused it');
      },
      () => () => {},
    ),
  ).rejects.toThrow('the daemon refused it');
});
