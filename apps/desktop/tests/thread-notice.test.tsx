// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { act as dispatchAct, workflow } from '../src/api';
import { canRestore } from '../src/SessionRestore';
import { hostsSnapshot, setHostsForTest } from '../src/hosts';
import { ThreadNotice } from '../src/ThreadNotice';
import type { TranscriptStale } from '../src/transcripts';
import {
  NOTICE_PRIORITY,
  threadNotice,
  type NoticeFacts,
  type ThreadNoticeKind,
} from '../src/noticeKind';
import type { Thread } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn(), workflow: vi.fn() }));

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const thread = (patch: Partial<Thread> = {}): Thread => ({
  id: 'caller',
  title: 'Caller',
  cwd: '/repo',
  model: 'test',
  effort: '',
  window: 0,
  contextWindow: null,
  instructions: '',
  placement: 'active',
  hold: '',
  position: 0,
  draft: '',
  document: '',
  scroll: 0,
  status: 'idle',
  unread: false,
  untitled: false,
  queuePaused: false,
  warp: null,
  ...patch,
});

const until = '2030-01-01T09:00:00Z';
const asleep = { until, reminder: 'Check the merge', pending: false };
const moved = { host: 'peer', name: 'Work Mac', at: '2026-10-21T00:00:00Z' };

/** Every value of every field the choice reads. */
const values = {
  status: ['idle', 'running', 'waiting', 'delegating', 'failed', 'disconnected', 'killed'],
  placement: ['active', 'backlog', 'retired'],
  hold: ['', 'Wait for the release'],
  sleep: [undefined, null, asleep, { ...asleep, pending: true }, { ...asleep, tick: true }],
  setup: [
    undefined,
    { state: 'preparing', detail: 'Preparing checkout' },
    { state: 'failed', detail: 'Checkout failed' },
  ],
  movedTo: [undefined, null, moved, { ...moved, pending: true }],
  delegation: [undefined, null, 'working', 'result_ready', 'finished'],
  persistent: [undefined, null, { tickSecs: 600 }],
} satisfies { [K in keyof NoticeFacts]: NoticeFacts[K][] };

function combinations(): NoticeFacts[] {
  let all: Partial<NoticeFacts>[] = [{}];
  for (const [field, options] of Object.entries(values))
    all = all.flatMap((facts) => options.map((value) => ({ ...facts, [field]: value })));
  return all as NoticeFacts[];
}

/** The states a thread is in, each decided on its own, with no order between them. */
function states(facts: NoticeFacts): Set<ThreadNoticeKind> {
  const found = new Set<ThreadNoticeKind>();
  if (facts.movedTo) found.add('moved');
  if (facts.placement === 'retired') found.add('retired');
  if (facts.sleep && !facts.sleep.pending && !(facts.persistent && facts.sleep.tick))
    found.add('sleeping');
  if (canRestore(thread(facts))) found.add('stopped');
  return found;
}

describe('which notice a thread shows', () => {
  it('shows the highest-priority state of every combination it can meet, and nothing otherwise', () => {
    const wrong: unknown[] = [];
    let checked = 0;
    for (const facts of combinations()) {
      checked++;
      const found = states(facts);
      const expected = NOTICE_PRIORITY.find((kind) => found.has(kind)) ?? null;
      const shown = threadNotice(facts);
      if (shown !== expected) wrong.push({ facts, shown, expected });
    }
    expect(wrong.slice(0, 3)).toEqual([]);
    expect(checked).toBe(7 * 3 * 2 * 5 * 3 * 4 * 5 * 3);
  });

  it('orders the states: moved, retired, sleeping, stopped', () => {
    expect(NOTICE_PRIORITY).toEqual(['moved', 'retired', 'sleeping', 'stopped']);
    const everything: NoticeFacts = {
      status: 'delegating',
      placement: 'retired',
      hold: '',
      sleep: asleep,
      movedTo: moved,
    };
    expect(threadNotice(everything)).toBe('moved');
    expect(threadNotice({ ...everything, movedTo: null })).toBe('retired');
    expect(threadNotice({ ...everything, movedTo: null, placement: 'active' })).toBe('sleeping');
    const awake: NoticeFacts = { ...everything, movedTo: null, placement: 'active', sleep: null };
    expect(threadNotice({ ...awake, status: 'disconnected' })).toBe('stopped');
  });

  it('offers Resume to exactly the threads the composer does, unless the copy moved away', () => {
    for (const facts of combinations()) {
      const shown = threadNotice(facts);
      if (shown === 'stopped') expect(canRestore(thread(facts))).toBe(true);
      if (canRestore(thread(facts))) expect(['stopped', 'moved']).toContain(shown);
    }
  });

  it('says nothing about a working thread, a pending sleep, or a failure', () => {
    expect(threadNotice(thread({ status: 'running' }))).toBeNull();
    expect(threadNotice(thread({ status: 'running', sleep: { ...asleep, pending: true } }))).toBe(
      null,
    );
    expect(threadNotice(thread({ status: 'failed' }))).toBeNull();
    expect(
      threadNotice(thread({ setup: { state: 'failed', detail: 'Checkout failed' } })),
    ).toBeNull();
    expect(
      threadNotice(
        thread({
          status: 'running',
          retry: { attempt: 2, maxAttempts: 5, retryAt: until, reason: 'gateway timeout' },
        }),
      ),
    ).toBeNull();
    expect(threadNotice(thread({ status: 'delegating' }))).toBeNull();
  });

  it('offers the stopped notice strip with Resume for a quota-cooled persistent thread', () => {
    const quotaThread = thread({
      status: 'failed',
      persistent: { tickSecs: 3600, failures: 1, retryAfter: until },
      sleep: { until, reminder: 'tick', pending: false, tick: true },
    });
    expect(threadNotice(quotaThread)).toBe('stopped');
    expect(canRestore(quotaThread)).toBe(true);
    // A non-tick explicit sleep still takes priority over stopped.
    expect(
      threadNotice(
        thread({
          status: 'failed',
          persistent: { tickSecs: 3600, failures: 1, retryAfter: until },
          sleep: asleep,
        }),
      ),
    ).toBe('sleeping');
    // Hold, retirement, or finished delegation still prevent offering Resume.
    expect(threadNotice({ ...quotaThread, hold: 'Paused' })).toBeNull();
    expect(threadNotice({ ...quotaThread, placement: 'retired' })).toBe('retired');
    expect(threadNotice({ ...quotaThread, delegation: 'finished' })).toBeNull();
  });
});

describe('the notice strip', () => {
  let root: ReturnType<typeof createRoot> | undefined;

  afterEach(() => {
    act(() => root?.unmount());
    root = undefined;
    document.body.replaceChildren();
    vi.resetAllMocks();
    vi.unstubAllGlobals();
  });

  function show(
    value: Thread,
    options: {
      stale?: TranscriptStale;
      save?: () => Promise<Thread>;
      fail?: (error: unknown) => void;
    } = {},
  ) {
    const host = document.querySelector<HTMLElement>('#strip') ?? document.createElement('div');
    host.id = 'strip';
    document.body.append(host);
    root ??= createRoot(host);
    act(() =>
      root!.render(
        <ThreadNotice
          thread={value}
          stale={options.stale}
          save={options.save ?? (() => Promise.resolve(value))}
          fail={options.fail ?? (() => {})}
        />,
      ),
    );
    return host;
  }

  it('renders nothing for a thread with nothing to say', () => {
    const host = show(thread());
    expect(host.childElementCount).toBe(0);
  });

  it('renders the quota cooldown notice with a working Resume action', async () => {
    vi.mocked(dispatchAct).mockResolvedValueOnce({ request: 'r-quota' });
    const host = show(
      thread({
        status: 'failed',
        persistent: { tickSecs: 3600, failures: 1, retryAfter: until },
        sleep: { until, reminder: 'tick', pending: false, tick: true },
      }),
    );
    expect(host.textContent).toContain('Quota limit reached — next tick ');
    const button = host.querySelector('button')!;
    expect(button.textContent).toBe('Resume');
    await act(async () => button.click());
    expect(dispatchAct).toHaveBeenCalledWith(
      expect.objectContaining({ action: 'resume', id: 'caller' }),
    );
  });

  it('acknowledges Wake now at once, sends the wake, and reports a failure', async () => {
    let reject: (error: Error) => void = () => {};
    vi.mocked(workflow).mockReturnValueOnce(
      new Promise((_resolve, fail) => {
        reject = fail;
      }),
    );
    const fail = vi.fn();
    const host = show(thread({ sleep: asleep }), { fail });
    const button = host.querySelector('button')!;
    act(() => button.click());
    expect(workflow).toHaveBeenCalledWith('caller', 'wake_thread');
    expect(button.disabled).toBe(true);
    const error = new Error('owner offline');
    await act(async () => reject(error));
    expect(fail).toHaveBeenCalledWith(error);
    expect(host.querySelector('button')!.disabled).toBe(false);
    expect(host.querySelector('[role="alert"]')).toBeNull();
    expect(host.textContent).not.toContain('owner offline');
  });

  it('restores a retired thread to Active, and offers a retired subthread no action', () => {
    const save = vi.fn(() => new Promise<Thread>(() => {}));
    const host = show(thread({ placement: 'retired' }), { save });
    act(() => host.querySelector('button')!.click());
    expect(save).toHaveBeenCalledWith({ id: 'caller', placement: 'active' });
    expect(host.querySelector('button')!.disabled).toBe(true);
    act(() => root!.unmount());
    root = undefined;
    const child = show(thread({ placement: 'retired', parent: 'lead' }), { save });
    expect(child.querySelector('.thread-notice')?.getAttribute('data-kind')).toBe('retired');
    expect(child.querySelector('button')).toBeNull();
  });

  it('swaps one state for another in the same row, and leaves when there is none', () => {
    const host = show(thread({ sleep: asleep }));
    const row = host.querySelector('.thread-notice-slot');
    expect(row).not.toBeNull();
    show(thread({ status: 'disconnected' }));
    expect(host.querySelector('.thread-notice-slot')).toBe(row);
    expect(host.querySelector('.thread-notice')?.getAttribute('data-kind')).toBe('stopped');
    show(thread());
    expect(host.childElementCount).toBe(0);
  });

  it('offers a moved thread no action here', () => {
    const host = show(thread({ status: 'disconnected', movedTo: moved }));
    expect(host.querySelector('.thread-notice')?.getAttribute('data-kind')).toBe('moved');
    expect(host.querySelector('button')).toBeNull();
  });

  it('shows not-up-to-date syncing and offline notices for behind peer transcripts and hides when current', () => {
    const prior = hostsSnapshot();
    try {
      act(() =>
        setHostsForTest({
          ...prior,
          self: { id: 'mac', name: 'Mac' },
          hosts: [{ id: 'vm', name: 'devbox', state: 'connected', synced: true }],
        }),
      );
      const remote = thread({ host: 'vm' });
      const host = show(remote, { stale: { host: 'vm', state: 'fetching' } });
      expect(host.querySelector('.thread-notice')?.getAttribute('data-kind')).toBe('syncing');
      expect(host.textContent).toContain('Not up to date — syncing with devbox');

      show(remote, { stale: undefined });
      expect(host.childElementCount).toBe(0);

      act(() =>
        setHostsForTest({
          ...prior,
          self: { id: 'mac', name: 'Mac' },
          hosts: [
            {
              id: 'vm',
              name: 'devbox',
              state: 'reconnecting',
              since: new Date(Date.now() - 5_000).toISOString(),
            },
          ],
        }),
      );
      show(remote, { stale: { host: 'devbox', state: 'fetching' } });
      expect(host.querySelector('.thread-notice')?.getAttribute('data-kind')).toBe('offline');
      expect(host.textContent).toContain('devbox is unreachable.');

      show(thread({ host: 'vm', placement: 'retired' }), {
        stale: { host: 'devbox', state: 'fetching' },
      });
      expect(host.querySelector('.thread-notice')?.getAttribute('data-kind')).toBe('retired');
      expect(host.querySelector('button')?.textContent).toBe('Restore');
    } finally {
      act(() => setHostsForTest(prior));
    }
  });
});
