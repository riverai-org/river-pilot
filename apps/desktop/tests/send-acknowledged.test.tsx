// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { listen } from '@tauri-apps/api/event';
import { ThreadChat } from '../src/ThreadChat';
import { backend } from '../src/api';
import {
  followOutbox,
  followOutcomes,
  holdsUnsent,
  outboxSnapshot,
  type StoredSend,
} from '../src/outbox';
import { rowsStore } from '../src/rows';
import { createTranscriptCache } from '../src/transcripts';
import { defaultConfig, type QueuedMessage, type Thread } from '../src/types';

vi.mock('../src/compose', () => ({
  useLaunchCommitted: () => true,
  launchCommitted: () => Promise.resolve(),
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }));
vi.mock('../src/ThreadHeader', () => ({ ThreadHeader: () => null }));
vi.mock('../src/SessionRestore', () => ({ ResumeThread: () => null }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  backend: vi.fn(async () => ({ docs: [], skills: [], invalidSkills: [] })),
  isLinkError: () => false,
}));

type Handler = (event: { payload: unknown }) => void;
const handlers = new Map<string, Handler>();
const publish = (event: { payload: unknown }) => handlers.get('river-pilot-compose')!(event);
let seq = 0;
/** What the host's change log says about a queued or sent message. */
const hostFrame = (frame: {
  kind: string;
  threadId: string;
  queued?: QueuedMessage[];
  item?: { id: string; [field: string]: unknown };
}) => {
  seq += 1;
  const entries = [
    ...(frame.queued ?? []).map((message) => ({
      tbl: 'queued_messages',
      key: message.id,
      thread: frame.threadId,
      seq,
      row: { id: message.id, thread_id: frame.threadId, body: message },
    })),
    ...(frame.item
      ? [
          {
            tbl: 'items',
            key: JSON.stringify([frame.threadId, frame.item.id]),
            thread: frame.threadId,
            seq,
            row: { thread_id: frame.threadId, id: frame.item.id, seq, body: frame.item },
          },
        ]
      : []),
  ];
  rowsStore.apply({ entries, through: seq });
};
let container: HTMLDivElement;
let root: Root;

beforeEach(async () => {
  vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout'] });
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal('matchMedia', () => ({
    matches: true,
    addEventListener() {},
    removeEventListener() {},
  }));
  vi.mocked(listen).mockImplementation(async (event, handler) => {
    handlers.set(event, handler as Handler);
    return () => {};
  });
  await followOutbox();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.useRealTimers();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

function busyThread(): Thread {
  return {
    id: crypto.randomUUID(),
    title: 'Busy',
    cwd: '/tmp',
    model: '',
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
    status: 'running',
    unread: false,
    untitled: false,
    queuePaused: false,
    warp: null,
  };
}

it.each(['steer', 'now'] as const)(
  'a %s message the host answered never shows as sending or failed again while host frames lag',
  async (delivery) => {
    const thread = busyThread();
    const id = crypto.randomUUID();
    const prompt = 'keep the north star in view';
    const transcripts = createTranscriptCache(async () => ({
      threadId: thread.id,
      items: [],
      before: null,
    }));
    await transcripts.ensure(thread.id);
    const render = (queued: QueuedMessage[]) =>
      act(async () =>
        root.render(
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={queued}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={vi.fn()}
            config={defaultConfig}
            openPalette={vi.fn()}
          />,
        ),
      );
    const states = () =>
      [...container.querySelectorAll('.pending-submission')].map((row) =>
        row.getAttribute('data-send-state'),
      );
    const stored: StoredSend = {
      id,
      host: 'vm',
      threadId: thread.id,
      prompt,
      skills: [],
      attachments: [],
      delivery,
      createdAt: '2026-11-02T20:29:00.000Z',
      state: 'delivering',
    };
    const host: QueuedMessage = {
      id,
      threadId: thread.id,
      prompt,
      skills: [],
      attachments: [],
      state: 'queued',
      steer: true,
    };

    await render([]);
    await act(async () => publish({ payload: { kind: 'outbox', pending: [stored] } }));
    expect(states()).toEqual(['delivering']);

    // The host's answer jumps ahead of its event frames.
    await act(async () => publish({ payload: { kind: 'delivered', id, threadId: thread.id } }));
    await act(async () => publish({ payload: { kind: 'outbox', pending: [] } }));
    expect(states()).toEqual(['delivered']);

    // The link is slow: no host frame for this message arrives for a while.
    await act(async () => vi.advanceTimersByTimeAsync(30_000));
    expect(states()).toEqual(['delivered']);

    // Late frames: the host queued the message, then handed it to the session.
    const frame = (queued: QueuedMessage[]) => {
      hostFrame({ kind: 'queue', threadId: thread.id, queued });
      return render(queued);
    };
    await frame([host]);
    expect(states()).toEqual(['delivered']);
    await frame([{ ...host, state: 'sending' }]);
    expect(states()).toEqual(['delivered']);

    expect(container.textContent).not.toContain('Not sent');

    await act(async () =>
      transcripts.apply({
        kind: 'item',
        threadId: thread.id,
        item: { id, threadId: thread.id, kind: 'user', state: 'complete', text: prompt },
      }),
    );
    await frame([]);
    expect(states()).toEqual([]);
    expect(container.querySelectorAll('.messages .message.user')).toHaveLength(1);
  },
);

it('keeps showing a delivered message as received when the host holds it again after a Stop', async () => {
  const thread = busyThread();
  const id = crypto.randomUUID();
  const transcripts = createTranscriptCache(async () => ({
    threadId: thread.id,
    items: [],
    before: null,
  }));
  await transcripts.ensure(thread.id);
  const render = (queued: QueuedMessage[]) =>
    act(async () =>
      root.render(
        <ThreadChat
          thread={{ ...thread, queuePaused: true }}
          transcripts={transcripts}
          controlItems={[]}
          queued={queued}
          detailsError=""
          save={vi.fn(async () => thread)}
          fail={vi.fn()}
          config={defaultConfig}
          openPalette={vi.fn()}
        />,
      ),
    );
  await render([]);
  await act(async () =>
    publish({
      payload: {
        kind: 'outbox',
        pending: [{ ...sent(id, thread.id), state: 'delivering' }],
      },
    }),
  );
  await act(async () => publish({ payload: { kind: 'delivered', id, threadId: thread.id } }));
  await act(async () => publish({ payload: { kind: 'outbox', pending: [] } }));
  const returned: QueuedMessage = {
    id,
    threadId: thread.id,
    prompt: 'stopped before the session took it',
    skills: [],
    attachments: [],
    state: 'queued',
    steer: true,
  };
  hostFrame({ kind: 'queue', threadId: thread.id, queued: [returned] });
  await render([returned]);
  const rows = container.querySelectorAll('.pending-submission');
  expect([...rows].map((row) => row.getAttribute('data-send-state'))).toEqual(['delivered']);
  expect(rows[0].querySelector('.delivery-mark')?.getAttribute('data-receipt')).toBe('received');
  expect(container.querySelector('[aria-label="Sent after this turn"]')).toBeNull();
});

it('forgets a delivered message once the host lists it, with no thread on screen', async () => {
  const threadId = crypto.randomUUID();
  const id = crypto.randomUUID();
  await act(async () =>
    publish({
      payload: { kind: 'outbox', pending: [{ ...sent(id, threadId), state: 'delivering' }] },
    }),
  );
  await act(async () => publish({ payload: { kind: 'delivered', id, threadId } }));
  await act(async () => publish({ payload: { kind: 'outbox', pending: [] } }));
  expect(outboxSnapshot(threadId).map((send) => send.state)).toEqual(['delivered']);
  hostFrame({
    kind: 'item',
    threadId,
    item: { id, threadId, kind: 'user', state: 'complete', text: 'sent' },
  });
  expect(outboxSnapshot(threadId)).toEqual([]);
});

it('forgets a delivered message once a peer lists it, with no thread on screen', async () => {
  const threadId = crypto.randomUUID();
  const id = crypto.randomUUID();
  await act(async () =>
    publish({
      payload: { kind: 'outbox', pending: [{ ...sent(id, threadId), state: 'delivering' }] },
    }),
  );
  await act(async () => publish({ payload: { kind: 'delivered', id, threadId } }));
  await act(async () => publish({ payload: { kind: 'outbox', pending: [] } }));
  expect(outboxSnapshot(threadId).map((send) => send.state)).toEqual(['delivered']);
  rowsStore.peer({
    threadId,
    event: {
      kind: 'item',
      threadId,
      item: { id, threadId, kind: 'user', state: 'complete', text: 'sent' },
    },
  });
  expect(outboxSnapshot(threadId)).toEqual([]);
});

function sent(id: string, threadId: string): StoredSend {
  return {
    id,
    host: 'vm',
    threadId,
    prompt: 'stopped before the session took it',
    skills: [],
    attachments: [],
    delivery: 'steer',
    createdAt: '2026-11-02T20:29:00.000Z',
    state: 'waiting',
  };
}

describe('delivery mark', () => {
  async function chat() {
    const thread = { ...busyThread(), status: 'idle' as const };
    const transcripts = createTranscriptCache(async () => ({
      threadId: thread.id,
      items: [],
      before: null,
    }));
    await transcripts.ensure(thread.id);
    await act(async () =>
      root.render(
        <ThreadChat
          thread={thread}
          transcripts={transcripts}
          controlItems={[]}
          queued={[]}
          detailsError=""
          save={vi.fn(async () => thread)}
          fail={vi.fn()}
          config={defaultConfig}
          openPalette={vi.fn()}
        />,
      ),
    );
    return { thread, transcripts };
  }
  const mark = () => container.querySelector('.pending-submission .delivery-mark');
  const outbox = (entry: StoredSend) =>
    act(async () => publish({ payload: { kind: 'outbox', pending: [entry] } }));
  const accept = (entry: StoredSend) =>
    act(async () => {
      publish({ payload: { kind: 'delivered', id: entry.id, threadId: entry.threadId } });
      publish({ payload: { kind: 'outbox', pending: [] } });
    });
  const sending = (threadId: string): StoredSend => ({
    ...sent(crypto.randomUUID(), threadId),
    delivery: 'now',
    createdAt: new Date().toISOString(),
    state: 'delivering',
  });

  it('shows a check and no indicator when the host accepts the message quickly', async () => {
    const { thread, transcripts } = await chat();
    const entry = sending(thread.id);
    await outbox(entry);
    expect(mark()?.getAttribute('data-receipt')).toBe('sending');
    expect(container.querySelector('.delivery-spinner')).toBeNull();
    await act(async () => vi.advanceTimersByTimeAsync(400));
    await accept(entry);
    expect(mark()?.getAttribute('data-receipt')).toBe('received');
    await act(async () => vi.advanceTimersByTimeAsync(5_000));
    expect(container.querySelector('.delivery-spinner')).toBeNull();
    expect(container.querySelector('[role="progressbar"]')).toBeNull();

    await act(async () =>
      transcripts.apply({
        kind: 'item',
        threadId: thread.id,
        item: {
          id: entry.id,
          threadId: thread.id,
          kind: 'user',
          state: 'complete',
          text: entry.prompt,
          at: entry.createdAt,
        },
      }),
    );
    hostFrame({ kind: 'item', threadId: thread.id, item: { id: entry.id, kind: 'user' } });
    await act(async () => {});
    expect(container.querySelectorAll('.pending-submission')).toHaveLength(0);
    expect(
      container
        .querySelector('.messages .message.user .delivery-mark')
        ?.getAttribute('data-receipt'),
    ).toBe('received');
  });

  it('shows a small indicator only once the accept is slow, then the check', async () => {
    const { thread } = await chat();
    const entry = sending(thread.id);
    await outbox(entry);
    await act(async () => vi.advanceTimersByTimeAsync(1_400));
    expect(container.querySelector('.delivery-spinner')).toBeNull();
    await act(async () => vi.advanceTimersByTimeAsync(200));
    expect(mark()?.getAttribute('data-slow')).toBe('true');
    expect(container.querySelector('.pending-submission .delivery-spinner')).not.toBeNull();
    await accept(entry);
    expect(mark()?.getAttribute('data-receipt')).toBe('received');
    expect(container.querySelector('.delivery-spinner')).toBeNull();
  });

  it('shows the indicator at once for a message restored long after it was sent', async () => {
    const { thread } = await chat();
    await outbox({ ...sending(thread.id), createdAt: '2026-11-02T20:29:00.000Z' });
    expect(container.querySelector('.pending-submission .delivery-spinner')).not.toBeNull();
  });

  it('shows the check once the host queue lists a message, before the send response', async () => {
    const thread = busyThread();
    const transcripts = createTranscriptCache(async () => ({
      threadId: thread.id,
      items: [],
      before: null,
    }));
    await transcripts.ensure(thread.id);
    const render = (queued: QueuedMessage[]) =>
      act(async () =>
        root.render(
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={queued}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={vi.fn()}
            config={defaultConfig}
            openPalette={vi.fn()}
          />,
        ),
      );
    const entry = { ...sending(thread.id), delivery: 'steer' as const };
    await render([]);
    await outbox(entry);
    expect(mark()?.getAttribute('data-receipt')).toBe('sending');
    await render([
      {
        id: entry.id,
        threadId: thread.id,
        prompt: entry.prompt,
        skills: [],
        attachments: [],
        state: 'sending',
      },
    ]);
    expect(container.querySelector('.pending-submission')?.getAttribute('data-send-state')).toBe(
      'delivered',
    );
    expect(mark()?.getAttribute('data-receipt')).toBe('received');
  });

  it('shows Not sent with Retry and no mark when the host refuses the message', async () => {
    const { thread } = await chat();
    const entry = sending(thread.id);
    await outbox(entry);
    await outbox({ ...entry, state: 'failed', failed: 'thread is retired' });
    const row = container.querySelector('.pending-submission')!;
    const error = row.nextElementSibling!;
    expect(error.matches('[role="alert"]')).toBe(true);
    expect(error.textContent).toContain('Not sent: thread is retired');
    expect([...error.querySelectorAll('button')].map((button) => button.textContent)).toContain(
      'Retry',
    );
    expect(row.querySelector('.delivery-mark')).toBeNull();
  });
});

/**
 * An owner that says where each message stands (`request_outcomes`): a
 * delivered message settles only on its item, its cancel, its thread going,
 * or the owner's answer, never on its queue row going missing.
 */
describe('a delivered message to an owner that says where it stands', () => {
  beforeEach(() => followOutcomes(() => 'signal'));
  afterEach(() => followOutcomes(() => 'legacy'));

  /** Changes `id`'s rows on this window's own host, as one tail batch. */
  const ownBatch = (
    threadId: string,
    id: string,
    rows: { queued?: QueuedMessage | null; item?: object; outcome?: string },
  ) => {
    seq += 1;
    const entries = [];
    if (rows.queued !== undefined)
      entries.push({
        tbl: 'queued_messages',
        key: id,
        thread: threadId,
        seq,
        row: rows.queued && { id, thread_id: threadId, body: rows.queued },
      });
    if (rows.outcome)
      entries.push({
        tbl: 'requests',
        key: id,
        thread: threadId,
        seq,
        row: { id, thread_id: threadId, body: { id, state: 'completed', outcome: rows.outcome } },
      });
    if (rows.item)
      entries.push({
        tbl: 'items',
        key: JSON.stringify([threadId, id]),
        thread: threadId,
        seq,
        row: { thread_id: threadId, id, seq, body: rows.item },
      });
    rowsStore.apply({ entries, through: seq });
  };
  const peerEvent = (event: Record<string, unknown> & { threadId: string; kind: string }) =>
    rowsStore.peer({ threadId: event.threadId, event: event as never });

  async function delivered(owner: 'own' | 'peer') {
    const threadId = crypto.randomUUID();
    const id = crypto.randomUUID();
    await act(async () =>
      publish({
        payload: { kind: 'outbox', pending: [{ ...sent(id, threadId), state: 'delivering' }] },
      }),
    );
    await act(async () => publish({ payload: { kind: 'delivered', id, threadId } }));
    await act(async () => publish({ payload: { kind: 'outbox', pending: [] } }));
    const queued: QueuedMessage = {
      id,
      threadId,
      prompt: 'stopped before the session took it',
      skills: [],
      attachments: [],
      state: 'sending',
      steer: true,
    };
    const item = { id, threadId, kind: 'user', state: 'complete', text: queued.prompt };
    const host = {
      list: () =>
        owner === 'own'
          ? ownBatch(threadId, id, { queued })
          : peerEvent({ kind: 'queue', threadId, queued: [queued] }),
      unlist: () =>
        owner === 'own'
          ? ownBatch(threadId, id, { queued: null })
          : peerEvent({ kind: 'queue', threadId, queued: [] }),
      item: () =>
        owner === 'own'
          ? ownBatch(threadId, id, { item })
          : peerEvent({ kind: 'item', threadId, item }),
      cancel: () =>
        owner === 'own'
          ? ownBatch(threadId, id, { queued: null, outcome: 'canceled' })
          : peerEvent({ kind: 'queue', threadId, queued: [], canceled: [id] }),
      edit: (prompt: string, state: QueuedMessage['state']) => {
        const edited = { ...queued, prompt, state, steer: false };
        if (owner === 'own') ownBatch(threadId, id, { queued: edited });
        else peerEvent({ kind: 'queue', threadId, queued: [edited] });
      },
    };
    const states = () => outboxSnapshot(threadId).map((send) => send.state);
    return { threadId, id, host, states };
  }

  it.each(['own', 'peer'] as const)(
    "stays through its %s host's queue and a batch that drops it before its item arrives",
    async (owner) => {
      const { host, states } = await delivered(owner);
      host.list();
      expect(states()).toEqual(['delivered']);
      host.unlist();
      expect(states()).toEqual(['delivered']);
      host.item();
      expect(states()).toEqual([]);
    },
  );

  it.each(['own', 'peer'] as const)(
    'settles on its item from the %s host, and its queue going after does not bring it back',
    async (owner) => {
      const { threadId, id, host, states } = await delivered(owner);
      host.list();
      host.item();
      expect(states()).toEqual([]);
      host.unlist();
      expect(states()).toEqual([]);
      // A delivery the window hears of after the item shows nothing again.
      await act(async () => publish({ payload: { kind: 'delivered', id, threadId } }));
      expect(states()).toEqual([]);
    },
  );

  it.each(['own', 'peer'] as const)(
    'settles when the %s host says it was canceled',
    async (owner) => {
      const { host, states } = await delivered(owner);
      host.list();
      host.cancel();
      expect(states()).toEqual([]);
    },
  );

  it.each(['own', 'peer'] as const)(
    "asks the %s host where it stands once a snapshot replaces the window's rows",
    async (owner) => {
      const { threadId, id, host, states } = await delivered(owner);
      host.list();
      const outcomes = new Map([[id, 'queued']]);
      vi.mocked(backend).mockImplementation(async (method: string) =>
        method === 'request_outcomes' ? Object.fromEntries(outcomes) : null,
      );
      const reload = () =>
        act(async () => {
          if (owner === 'own') rowsStore.reset({ entries: [], through: ++seq });
          else rowsStore.peersLoaded([threadId]);
        });
      // Still waiting: kept.
      await reload();
      expect(backend).toHaveBeenCalledWith('request_outcomes', { threadId, ids: [id] });
      expect(states()).toEqual(['delivered']);
      // Taken by the agent while the window was away: kept until its item shows.
      outcomes.set(id, 'accepted');
      await reload();
      expect(states()).toEqual(['delivered']);
      // Removed by another window while this one was away: settled.
      outcomes.set(id, 'canceled');
      await reload();
      expect(states()).toEqual([]);
    },
  );

  it('settles a message long since delivered once its owner says twice it took it', async () => {
    const { threadId, id, host, states } = await delivered('peer');
    host.list();
    host.unlist();
    const answer = (outcome: string) =>
      vi
        .mocked(backend)
        .mockImplementation(async (method: string) =>
          method === 'request_outcomes' ? { [id]: outcome } : null,
        );
    answer('queued');
    await act(async () => vi.advanceTimersByTimeAsync(120_000));
    expect(backend).toHaveBeenCalledWith('request_outcomes', { threadId, ids: [id] });
    expect(states()).toEqual(['delivered']);
    // Taken a moment ago: its item may still be on its way.
    answer('accepted');
    await act(async () => vi.advanceTimersByTimeAsync(120_000));
    expect(states()).toEqual(['delivered']);
    await act(async () => vi.advanceTimersByTimeAsync(120_000));
    expect(states()).toEqual([]);
  });

  it.each(['own', 'peer'] as const)(
    'keeps a message the %s host canceled before the window heard it delivered from showing',
    async (owner) => {
      const threadId = crypto.randomUUID();
      const id = crypto.randomUUID();
      await act(async () =>
        publish({
          payload: { kind: 'outbox', pending: [{ ...sent(id, threadId), state: 'delivering' }] },
        }),
      );
      if (owner === 'own') ownBatch(threadId, id, { queued: null, outcome: 'canceled' });
      else peerEvent({ kind: 'queue', threadId, queued: [], canceled: [id] });
      await act(async () => publish({ payload: { kind: 'delivered', id, threadId } }));
      await act(async () => publish({ payload: { kind: 'outbox', pending: [] } }));
      expect(outboxSnapshot(threadId)).toEqual([]);
    },
  );

  it('shows it as the queue last listed it, edited and in its turn, until its item arrives', async () => {
    const { threadId, host } = await delivered('own');
    host.list();
    host.edit('an edit made while it waited', 'sending');
    host.unlist();
    const [shown] = outboxSnapshot(threadId);
    expect([shown.item.text, shown.delivery, shown.state]).toEqual([
      'an edit made while it waited',
      'steer',
      'delivered',
    ]);
  });

  it("shows it as a peer's snapshot lists it, through its queue row going, until its item arrives", async () => {
    const { threadId, id, host, states } = await delivered('peer');
    host.list();
    // While the link was down, the user edited it and its turn came: the
    // snapshot that reconnects lists it so, with no queue event of its own.
    const sending: QueuedMessage = {
      id,
      threadId,
      prompt: 'edited while the link was down',
      skills: [],
      attachments: [],
      state: 'sending',
    };
    vi.mocked(backend).mockImplementation(async (method: string) =>
      method === 'request_outcomes' ? { [id]: 'queued' } : null,
    );
    await act(async () => rowsStore.peersLoaded([threadId], [sending]));
    host.unlist();
    const [shown] = outboxSnapshot(threadId);
    expect([shown.item.text, shown.delivery, shown.state]).toEqual([
      sending.prompt,
      'steer',
      'delivered',
    ]);
    host.item();
    expect(states()).toEqual([]);
  });

  it('shows the form the queue listed before the window heard it delivered', async () => {
    const threadId = crypto.randomUUID();
    const id = crypto.randomUUID();
    await act(async () =>
      publish({
        payload: { kind: 'outbox', pending: [{ ...sent(id, threadId), state: 'delivering' }] },
      }),
    );
    const edited: QueuedMessage = {
      id,
      threadId,
      prompt: 'edited before the delivery was heard',
      skills: [],
      attachments: [],
      state: 'sending',
    };
    ownBatch(threadId, id, { queued: edited });
    await act(async () => publish({ payload: { kind: 'delivered', id, threadId } }));
    await act(async () => publish({ payload: { kind: 'outbox', pending: [] } }));
    ownBatch(threadId, id, { queued: null });
    const [shown] = outboxSnapshot(threadId);
    expect([shown.item.text, shown.delivery]).toEqual([edited.prompt, 'steer']);
  });

  it('settles a message only a grace after its owner first said it took it, whatever other sends ask', async () => {
    const first = await delivered('peer');
    await act(async () => vi.advanceTimersByTimeAsync(1_000));
    const threadId = first.threadId;
    const second = crypto.randomUUID();
    await act(async () =>
      publish({
        payload: {
          kind: 'outbox',
          pending: [{ ...sent(second, threadId), state: 'delivering' }],
        },
      }),
    );
    await act(async () => publish({ payload: { kind: 'delivered', id: second, threadId } }));
    vi.mocked(backend).mockImplementation(async (method: string) =>
      method === 'request_outcomes' ? { [first.id]: 'accepted', [second]: 'accepted' } : null,
    );
    const shown = () => outboxSnapshot(threadId).map((send) => send.item.id);
    // The first's poll: both taken a moment ago.
    await act(async () => vi.advanceTimersByTimeAsync(119_000));
    expect(shown()).toEqual([first.id, second]);
    // The second's poll a second later settles neither.
    await act(async () => vi.advanceTimersByTimeAsync(1_000));
    expect(shown()).toEqual([first.id, second]);
    await act(async () => vi.advanceTimersByTimeAsync(119_000));
    expect(shown()).toEqual([]);
  });

  it('holds no unsent message once the host has it, so the thread closes', async () => {
    const threadId = crypto.randomUUID();
    const id = crypto.randomUUID();
    await act(async () =>
      publish({
        payload: { kind: 'outbox', pending: [{ ...sent(id, threadId), state: 'delivering' }] },
      }),
    );
    expect(holdsUnsent(threadId)).toBe(true);
    await act(async () => publish({ payload: { kind: 'delivered', id, threadId } }));
    expect(outboxSnapshot(threadId).map((send) => send.state)).toEqual(['delivered']);
    expect(holdsUnsent(threadId)).toBe(false);
  });

  it('keeps how a message settles once known, through a link that drops', async () => {
    const { host, states } = await delivered('peer');
    host.list();
    // The owner's link drops: the window can no longer tell what it runs.
    followOutcomes(() => undefined);
    host.list();
    host.unlist();
    expect(states()).toEqual(['delivered']);
    vi.mocked(backend).mockImplementation(async () => {
      throw new Error('the owner is not linked');
    });
    await act(async () => vi.advanceTimersByTimeAsync(120_000));
    expect(states()).toEqual(['delivered']);
    host.item();
    expect(states()).toEqual([]);
  });

  it('asks no one where a message stands until it can tell its owner answers', async () => {
    followOutcomes(() => undefined);
    const { threadId, id, host, states } = await delivered('peer');
    host.list();
    host.unlist();
    vi.mocked(backend).mockImplementation(async (method: string) =>
      method === 'request_outcomes' ? { [id]: 'canceled' } : null,
    );
    await act(async () => vi.advanceTimersByTimeAsync(120_000));
    expect(backend).not.toHaveBeenCalledWith('request_outcomes', expect.anything());
    expect(states()).toEqual(['delivered']);
    // Its owner's link comes up, running a daemon that answers.
    followOutcomes(() => 'signal');
    await act(async () => vi.advanceTimersByTimeAsync(120_000));
    expect(backend).toHaveBeenCalledWith('request_outcomes', { threadId, ids: [id] });
    expect(states()).toEqual([]);
  });

  it('settles a message as before once its owner goes back to a daemon that does not say', async () => {
    const { host, states } = await delivered('peer');
    host.list();
    // The owner goes back to an older daemon; the user takes the message off
    // its queue there, which says nothing of it but the row going.
    followOutcomes(() => 'legacy');
    vi.mocked(backend).mockClear();
    host.unlist();
    await act(async () => vi.advanceTimersByTimeAsync(120_000));
    expect(backend).not.toHaveBeenCalledWith('request_outcomes', expect.anything());
    expect(states()).toEqual([]);
  });

  it('keeps a message whose owner it cannot tell yet, and settles it as before once its owner is older', async () => {
    followOutcomes(() => undefined);
    const { host, states } = await delivered('peer');
    host.list();
    host.unlist();
    expect(states()).toEqual(['delivered']);
    followOutcomes(() => 'legacy');
    host.list();
    expect(states()).toEqual([]);
  });

  it('keeps the message on screen, in its place, from the queue row to its item', async () => {
    const thread = busyThread();
    const { id, host } = await deliveredTo(thread.id);
    const transcripts = createTranscriptCache(async () => ({
      threadId: thread.id,
      items: [],
      before: null,
    }));
    await transcripts.ensure(thread.id);
    rowsStore.onChanges((changes) => transcripts.applyRows(changes));
    const render = (queued: QueuedMessage[]) =>
      act(async () =>
        root.render(
          <ThreadChat
            thread={thread}
            transcripts={transcripts}
            controlItems={[]}
            queued={queued}
            detailsError=""
            save={vi.fn(async () => thread)}
            fail={vi.fn()}
            config={defaultConfig}
            openPalette={vi.fn()}
          />,
        ),
      );
    // A pending row is a user message too.
    const shown = () => container.querySelectorAll('.messages .message.user').length;
    await render([]);
    expect(shown()).toBe(1);
    host.list();
    await render([host.queued]);
    expect(shown()).toBe(1);
    // The batch that takes it off the queue comes before the one with its item.
    host.unlist();
    await render([]);
    expect(shown()).toBe(1);
    await act(async () => host.item());
    await render([]);
    expect(shown()).toBe(1);
    expect(container.querySelector('.pending-submission')).toBeNull();
    expect(id).toBeTruthy();
  });

  async function deliveredTo(threadId: string) {
    const id = crypto.randomUUID();
    await act(async () =>
      publish({
        payload: { kind: 'outbox', pending: [{ ...sent(id, threadId), state: 'delivering' }] },
      }),
    );
    await act(async () => publish({ payload: { kind: 'delivered', id, threadId } }));
    await act(async () => publish({ payload: { kind: 'outbox', pending: [] } }));
    const queued: QueuedMessage = {
      id,
      threadId,
      prompt: 'stopped before the session took it',
      skills: [],
      attachments: [],
      state: 'sending',
      steer: true,
    };
    const item = { id, threadId, kind: 'user', state: 'complete', text: queued.prompt };
    return {
      id,
      host: {
        queued,
        list: () => ownBatch(threadId, id, { queued }),
        unlist: () => ownBatch(threadId, id, { queued: null }),
        item: () => ownBatch(threadId, id, { item }),
      },
    };
  }
});
