// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { listen } from '@tauri-apps/api/event';
import { ThreadChat } from '../src/ThreadChat';
import { followOutbox, followOutcomes, followTranscripts, type StoredSend } from '../src/outbox';
import { rowsStore } from '../src/rows';
import { createTranscriptCache, HOLD_MS, type TranscriptPage } from '../src/transcripts';
import {
  defaultConfig,
  type Item,
  type QueuedMessage,
  type RuntimeEvent,
  type Thread,
} from '../src/types';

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
const compose = (payload: unknown) => handlers.get('river-pilot-compose')!({ payload });

let container: HTMLDivElement;
let root: Root;
const cleanups: (() => void)[] = [];

beforeEach(async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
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
  followOutcomes(() => 'signal');
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  for (const cleanup of cleanups.splice(0)) cleanup();
  container.remove();
  vi.useRealTimers();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

const thread = (id: string): Thread => ({
  id,
  title: 'On a linked computer',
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
  host: 'peer',
});

/** The transcript on screen, top to bottom: each message once, by its text. */
const shown = () =>
  [...container.querySelectorAll('.messages article.message, .messages .pending-submission')]
    .filter((node) => !node.parentElement?.closest('.pending-submission'))
    .map(
      (node) =>
        /(send \d|the reply|earlier|approve this|from a phone)/.exec(node.textContent ?? '')?.[0] ??
        '?',
    );

/** Pairs shown in both samples whose relative order changed, as `stall.mjs` checks. */
function moved(before: string[], after: string[]) {
  const kept = before.filter((key) => after.includes(key));
  const now = after.filter((key) => kept.includes(key));
  return kept.join() === now.join() ? null : { before: kept, after: now };
}

/**
 * A thread on a linked computer whose link dropped and is coming back, not
 * caught up yet. `earlier` is in the loaded transcript. Three sends were
 * delivered; what the owner wrote for them before this window was listening
 * again reaches it only in the next page.
 */
async function reconnecting({ before = null }: { before?: number | null } = {}) {
  const id = crypto.randomUUID();
  const ids = [1, 2, 3].map(() => crypto.randomUUID());
  const row = (item: Partial<Item> & Pick<Item, 'id' | 'kind' | 'text' | 'seq'>): Item => ({
    threadId: id,
    state: 'complete',
    ...item,
  });
  const earlier = row({
    id: 'earlier',
    kind: 'assistant',
    state: 'running',
    text: 'earlier',
    seq: 1,
    rev: 1,
  });
  const user = (n: number) => row({ id: ids[n - 1], kind: 'user', text: `send ${n}`, seq: 1 + n });
  const reply = row({
    id: 'reply',
    kind: 'assistant',
    state: 'running',
    text: 'the reply',
    seq: 9,
    rev: 1,
  });
  const reads: { resolve: (page: TranscriptPage) => void; reject: (error: Error) => void }[] = [];
  let behind = false;
  const transcripts = createTranscriptCache(
    () => new Promise((resolve, reject) => reads.push({ resolve, reject })),
    undefined,
    () => true,
    () => behind,
  );
  cleanups.push(followTranscripts(transcripts));
  const opened = transcripts.ensure(id);
  reads.shift()!.resolve({ threadId: id, items: [earlier], before });
  await opened;
  const render = (queued: QueuedMessage[] = []) =>
    root.render(
      <ThreadChat
        thread={thread(id)}
        transcripts={transcripts}
        controlItems={[]}
        queued={queued}
        detailsError=""
        save={vi.fn(async () => thread(id))}
        fail={vi.fn()}
        config={defaultConfig}
        openPalette={vi.fn()}
      />,
    );
  await act(async () => render());
  const sends = [1, 2, 3].map((n): StoredSend => ({
    id: ids[n - 1],
    host: 'peer',
    threadId: id,
    prompt: `send ${n}`,
    skills: [],
    attachments: [],
    delivery: 'steer',
    createdAt: `2026-12-22T00:00:0${n}.000Z`,
    state: 'delivering',
  }));
  await act(async () => compose({ kind: 'outbox', pending: sends }));
  await act(async () => {
    for (const send of sends) compose({ kind: 'delivered', id: send.id, threadId: id });
    compose({ kind: 'outbox', pending: [] });
  });
  behind = true;
  const samples = [shown()];
  expect(samples[0]).toEqual(['earlier', 'send 1', 'send 2', 'send 3']);
  const step = async (run: () => void) => {
    await act(async () => run());
    samples.push(shown());
  };
  const event = (event: Omit<RuntimeEvent, 'threadId'>) =>
    step(() => {
      transcripts.apply({ ...event, threadId: id });
      rowsStore.peer({ threadId: id, event: { ...event, threadId: id } });
    });
  return {
    id,
    samples,
    row,
    user,
    reply,
    event,
    live: (item: Item) => event({ kind: 'item', item }),
    queue: (queued: QueuedMessage[]) => step(() => render(queued)),
    /** The hub says the owner may have written more, as it does before and after it catches up. */
    stale: () => step(() => transcripts.reread([id], true)),
    /** The hub caught up with the owner, and says so. */
    synced: () =>
      step(() => {
        behind = false;
        transcripts.reread([id]);
      }),
    /** The window's own connection to the hub came back, whatever the owner's does. */
    recovered: () => step(() => transcripts.reread([id])),
    listed: () => step(() => (behind = false)),
    dropped: () => step(() => (behind = true)),
    page: (
      items: Item[] = [earlier, user(1), user(2), user(3), reply],
      page: Partial<TranscriptPage> = {},
    ) => step(() => reads.shift()!.resolve({ threadId: id, items, before: null, ...page })),
    scrollUp: () => step(() => void transcripts.earlier(id)),
    /** Its parent's history changed: the thread is read again from nothing. */
    renewed: () => step(() => transcripts.reread([id], true, true)),
    fails: () => step(() => reads.shift()!.reject(new Error('[link] peer is offline'))),
    wait: async (ms: number) => {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(ms);
      });
      samples.push(shown());
    },
    /** A snapshot of what asks the user, as the hub sends one. */
    asks: (open: Item[]) => step(() => transcripts.reconcileControls([id], open)),
    rows: () => transcripts.get(id).items.map((item) => item.id),
    text: () => container.querySelector('.messages')!.textContent,
  };
}

const settled = ['earlier', 'send 1', 'send 2', 'send 3', 'the reply'];

/** No row changed places, and each send was on screen exactly once throughout. */
function steady(samples: string[][], last = settled) {
  const told = JSON.stringify(samples);
  expect(samples.at(-1), told).toEqual(last);
  for (const [index, rows] of samples.entries()) {
    for (const send of ['send 1', 'send 2', 'send 3'])
      expect(
        rows.filter((row) => row === send),
        `${send} in sample ${index} of ${told}`,
      ).toEqual([send]);
    if (index) expect(moved(samples[index - 1], rows), told).toBeNull();
  }
}

describe('rows that reach the window ahead of the ones before them', () => {
  it('keeps a reply in place when it arrives while the page is read again', async () => {
    const at = await reconnecting();
    await at.synced();
    await at.live(at.reply);
    await at.page();
    steady(at.samples);
  });

  it('keeps a reply in place when it arrives before the page is asked for again', async () => {
    const at = await reconnecting();
    await at.live(at.reply);
    await at.synced();
    await at.page();
    steady(at.samples);
  });

  it('keeps sends in order when a later one arrives first', async () => {
    const at = await reconnecting();
    await at.stale();
    await at.live(at.user(2));
    await at.live(at.user(3));
    // Read before the owner wrote any of them.
    await at.page([at.row({ id: 'earlier', kind: 'assistant', text: 'earlier', seq: 1 })]);
    await at.synced();
    await at.live(at.reply);
    await at.page();
    steady(at.samples);
  });
});

describe('rows kept back while a thread catches up', () => {
  it('show in order once the wait is over when the page never lands', async () => {
    const at = await reconnecting();
    await at.live(at.reply);
    await at.live(at.user(3));
    await at.live(at.user(2));
    await at.synced();
    await at.wait(HOLD_MS - 1);
    expect(at.samples.at(-1)).toEqual(['earlier', 'send 1', 'send 2', 'send 3']);
    await at.wait(1);
    expect(at.samples.at(-1)).toEqual(['earlier', 'send 2', 'send 3', 'the reply', 'send 1']);
    // The read still hangs: what comes now shows at once.
    await at.live({ ...at.reply, text: 'the reply, whole', state: 'complete' });
    expect(at.text()).toContain('the reply, whole');
    await at.live(at.row({ id: 'next', kind: 'assistant', text: 'approve this', seq: 10 }));
    expect(at.samples.at(-1)).toContain('approve this');
    await at.page();
    expect(at.samples.at(-1)).toEqual([...settled, 'approve this']);
  });

  it('show once the wait is over when the link never catches up', async () => {
    const at = await reconnecting();
    await at.live(at.reply);
    await at.wait(HOLD_MS);
    expect(at.samples.at(-1)).toContain('the reply');
  });

  it('stay in place through a second drop while the page is read', async () => {
    const at = await reconnecting();
    await at.synced();
    await at.live(at.user(2));
    await at.dropped();
    await at.fails();
    await at.live(at.reply);
    await at.synced();
    await at.page();
    steady(at.samples);
  });

  it('show once the wait is over when a second drop lasts', async () => {
    const at = await reconnecting();
    await at.synced();
    await at.live(at.reply);
    await at.wait(HOLD_MS / 2);
    await at.dropped();
    await at.fails();
    expect(at.samples.at(-1)).not.toContain('the reply');
    await at.wait(HOLD_MS / 2);
    expect(at.samples.at(-1)).toContain('the reply');
  });

  it('show at once when the page fails to load', async () => {
    const at = await reconnecting();
    await at.live(at.user(1));
    await at.live(at.user(2));
    await at.live(at.user(3));
    await at.live(at.reply);
    await at.synced();
    await at.fails();
    steady(at.samples);
  });

  it('do not bring back a row its host discarded meanwhile', async () => {
    const at = await reconnecting();
    await at.live(at.reply);
    await at.event({ kind: 'retry', discarded: ['reply'] });
    await at.synced();
    await at.fails();
    steady(at.samples, ['earlier', 'send 1', 'send 2', 'send 3']);
  });

  it('do not bring back an alert dismissed meanwhile', async () => {
    const at = await reconnecting();
    const alert = at.row({
      id: 'alert',
      kind: 'system',
      state: 'pending',
      text: 'approve this',
      seq: 10,
    });
    await at.live(at.reply);
    await at.live(alert);
    expect(at.samples.at(-1)).toContain('approve this');
    await at.asks([]);
    expect(at.samples.at(-1)).not.toContain('approve this');
    await at.wait(HOLD_MS);
    expect(at.samples.at(-1)).toContain('the reply');
    expect(at.samples.at(-1)).not.toContain('approve this');
  });

  it('do not bring back a tool that finished meanwhile as still running', async () => {
    const at = await reconnecting();
    await at.live(
      at.row({
        id: 'tool',
        kind: 'tool',
        state: 'running',
        text: '',
        seq: 8,
        tool: { name: 'bash', arguments: {} },
      }),
    );
    await at.live(at.reply);
    await at.asks([]);
    await at.wait(HOLD_MS);
    expect(at.rows()).toContain('reply');
    expect(at.rows()).not.toContain('tool');
  });

  it('do not undo a page that landed while another read followed it and hung', async () => {
    const at = await reconnecting();
    const unnumbered: Item = { ...at.reply, rev: undefined };
    await at.live(unnumbered);
    await at.synced();
    await at.stale();
    await at.page([
      at.row({ id: 'earlier', kind: 'assistant', text: 'earlier', seq: 1 }),
      at.user(1),
      at.user(2),
      at.user(3),
      { ...unnumbered, text: 'the reply, further on' },
    ]);
    await at.live(at.row({ id: 'next', kind: 'assistant', text: 'approve this', seq: 10 }));
    expect(at.samples.at(-1)).toEqual(settled);
    await at.wait(HOLD_MS);
    expect(at.text()).toContain('the reply, further on');
    expect(at.samples.at(-1)).toEqual([...settled, 'approve this']);
    steady(at.samples, [...settled, 'approve this']);
  });

  it('leave a page its newer text when it has only some of them', async () => {
    const at = await reconnecting();
    const unnumbered: Item = { ...at.reply, rev: undefined };
    await at.live(at.user(2));
    await at.live(unnumbered);
    await at.recovered();
    await at.page([
      at.row({ id: 'earlier', kind: 'assistant', text: 'earlier', seq: 1 }),
      { ...unnumbered, text: 'the reply, further on' },
    ]);
    await at.wait(HOLD_MS);
    expect(at.text()).toContain('the reply, further on');
    expect(at.samples.at(-1)).toEqual(['earlier', 'send 2', 'the reply', 'send 1', 'send 3']);
  });

  it('wait their own time after their thread was dropped from memory and opened again', async () => {
    const row = (seq: number): Item => ({
      id: `row-${seq}`,
      threadId: 'peer',
      kind: 'assistant',
      state: 'complete',
      text: `row ${seq}`,
      seq,
    });
    const transcripts = createTranscriptCache(
      async () => ({ threadId: 'peer', items: [row(1)], before: null }),
      { threads: 0, bytes: 0 },
      () => true,
      () => true,
    );
    const seqs = () => transcripts.get('peer').items.map((item) => item.seq);
    const leave = transcripts.subscribe('peer', vi.fn());
    await transcripts.ensure('peer');
    transcripts.applyLive('peer', row(2));
    leave();
    await Promise.resolve();
    expect(seqs()).toEqual([]);
    vi.advanceTimersByTime(HOLD_MS - 1);
    transcripts.subscribe('peer', vi.fn());
    await transcripts.ensure('peer');
    transcripts.applyLive('peer', row(3));
    vi.advanceTimersByTime(1);
    expect(seqs()).toEqual([1]);
    vi.advanceTimersByTime(HOLD_MS - 1);
    expect(seqs()).toEqual([1, 3]);
  });

  it('wait through a page read before the hub caught up with their host', async () => {
    const at = await reconnecting();
    await at.live(at.reply);
    await at.recovered();
    await at.page([at.row({ id: 'earlier', kind: 'assistant', text: 'earlier', seq: 1 })]);
    expect(at.samples.at(-1)).not.toContain('the reply');
    await at.synced();
    await at.page();
    steady(at.samples);
  });

  it('show after a page that has none of them, when no other comes', async () => {
    const at = await reconnecting();
    await at.live(at.user(2));
    await at.live(at.reply);
    await at.recovered();
    await at.page([at.row({ id: 'earlier', kind: 'assistant', text: 'earlier', seq: 1 })]);
    expect(at.samples.at(-1)).toEqual(['earlier', 'send 1', 'send 2', 'send 3']);
    await at.wait(HOLD_MS);
    expect(at.samples.at(-1)).toEqual(['earlier', 'send 2', 'the reply', 'send 1', 'send 3']);
  });

  it('keep back what follows them when the link is listed as synced first', async () => {
    const at = await reconnecting();
    await at.live(at.user(2));
    await at.listed();
    await at.live(at.reply);
    await at.synced();
    await at.page();
    steady(at.samples);
  });

  it('do not take the page back to older text from a host that numbers no writes', async () => {
    const at = await reconnecting();
    const unnumbered: Item = { ...at.reply, rev: undefined };
    await at.live({ ...unnumbered, text: 'the reply' });
    await at.synced();
    await at.page([
      at.row({ id: 'earlier', kind: 'assistant', text: 'earlier', seq: 1 }),
      at.user(1),
      at.user(2),
      at.user(3),
      { ...unnumbered, text: 'the reply, further on' },
    ]);
    steady(at.samples);
    expect(at.text()).toContain('the reply, further on');
  });

  it('wait through a page of older history and one the hub marks stale', async () => {
    const at = await reconnecting({ before: 1 });
    await at.live(at.reply);
    await at.scrollUp();
    await at.listed();
    await at.page([], { before: null });
    expect(at.samples.at(-1)).not.toContain('the reply');
    await at.synced();
    await at.page([at.row({ id: 'earlier', kind: 'assistant', text: 'earlier', seq: 1 })], {
      stale: { host: 'peer', state: 'fetching' },
    });
    expect(at.samples.at(-1)).not.toContain('the reply');
    await at.stale();
    await at.page();
    steady(at.samples);
  });

  it('stay in place when the thread is read again from nothing', async () => {
    const at = await reconnecting();
    await at.live(at.user(2));
    await at.live(at.reply);
    await at.renewed();
    await at.synced();
    await at.page();
    await at.page();
    steady(at.samples);
  });

  it('are kept back again when the link comes back after a long drop', async () => {
    const at = await reconnecting();
    await at.live(at.user(1));
    await at.wait(HOLD_MS);
    await at.synced();
    await at.live(at.user(3));
    expect(at.samples.at(-1)).toEqual(['earlier', 'send 1', 'send 2', 'send 3']);
    await at.page();
    steady(at.samples);
  });

  it('never hide a send to a host that says nothing but its queue', async () => {
    followOutcomes(() => 'legacy');
    const at = await reconnecting();
    await at.queue([
      {
        id: at.user(3).id,
        threadId: at.id,
        prompt: 'send 3',
        skills: [],
        attachments: [],
        state: 'queued',
        steer: true,
      },
    ]);
    await at.live(at.user(3));
    await at.queue([]);
    await at.live(at.user(2));
    await at.live(at.reply);
    await at.synced();
    await at.page();
    expect(at.samples.at(-1)).toEqual(settled);
    for (const rows of at.samples)
      for (const send of ['send 1', 'send 2', 'send 3'])
        expect(rows.filter((row) => row === send)).toEqual([send]);
  });

  it('leave a row on screen streaming and an alert showing', async () => {
    const at = await reconnecting();
    await at.live(at.reply);
    await at.live(
      at.row({
        id: 'earlier',
        kind: 'assistant',
        state: 'running',
        text: 'earlier, and more',
        seq: 1,
        rev: 2,
      }),
    );
    expect(at.text()).toContain('earlier, and more');
    await at.live(at.row({ id: 'alert', kind: 'system', text: 'approve this', seq: 10 }));
    expect(at.samples.at(-1)).toContain('approve this');
    expect(at.samples.at(-1)).not.toContain('the reply');
  });

  it('do not hide a message another device sent as it leaves the queue', async () => {
    const at = await reconnecting();
    const phone = at.row({ id: 'phone', kind: 'user', text: 'from a phone', seq: 8 });
    await at.queue([
      {
        id: 'phone',
        threadId: at.id,
        prompt: 'from a phone',
        skills: [],
        attachments: [],
        state: 'queued',
        steer: true,
      },
    ]);
    expect(at.samples.at(-1)).toContain('from a phone');
    await at.live(phone);
    await at.queue([]);
    expect(at.samples.at(-1)).toContain('from a phone');
  });

  it('do not wait when no link dropped', async () => {
    const at = await reconnecting();
    await at.synced();
    await at.page();
    await at.stale();
    await at.live(at.row({ id: 'next', kind: 'assistant', text: 'from a phone', seq: 10 }));
    expect(at.samples.at(-1)).toEqual([...settled, 'from a phone']);
  });
});
