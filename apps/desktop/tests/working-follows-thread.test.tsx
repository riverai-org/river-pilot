// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RunningCalls } from '../src/hooks';
import { Transcript } from '../src/ThreadChat';
import { applyTranscriptEvent } from '../src/transcripts';
import type { TurnEntry } from '../src/transcriptView';
import type { Item, Thread } from '../src/types';

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('matchMedia', () => ({ matches: true }));
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.useFakeTimers();
  vi.setSystemTime(new Date('2026-12-25T08:16:27Z'));
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const threadId = 'coordinator';
/** A background call from hours before whose end the window never heard: the link was down. */
const missedEnd: Item = {
  id: 'watch',
  threadId,
  kind: 'tool',
  state: 'running',
  text: '',
  at: '2026-12-25T04:04:43.699Z',
  tool: { name: 'watch_pr', arguments: {} },
  seq: 5,
};
const earlierReply: Item = {
  id: 'earlier',
  threadId,
  kind: 'assistant',
  state: 'complete',
  display: 'reply',
  text: 'Waiting for the two-hour check.',
  at: '2026-12-25T04:57:29.172Z',
  doneAt: '2026-12-25T04:57:42.304Z',
  seq: 10,
};
const peer: Item = {
  id: 'completion:request:0',
  threadId,
  kind: 'peer',
  state: 'complete',
  display: 'reply',
  text: 'The two-hour check passed.',
  from: 'captain',
  peer: { kind: 'result', requestId: 'request' },
  at: '2026-12-25T07:56:12.304Z',
  doneAt: '2026-12-25T07:56:12.304Z',
  seq: 20,
};
const thought = (state: Item['state']): Item => ({
  id: 'turn/0',
  threadId,
  kind: 'reasoning',
  state,
  display: 'reply',
  text: '**Confirming the state**',
  at: '2026-12-25T07:56:22.223Z',
  ...(state === 'complete' && { doneAt: '2026-12-25T07:56:22.687Z' }),
  seq: 21,
});
/** The turn ends quietly, with a reply that says nothing. */
const quietReply = (state: Item['state']): Item => ({
  id: 'turn/1',
  threadId,
  kind: 'assistant',
  state,
  display: 'reply',
  text: '',
  at: '2026-12-25T07:56:22.688Z',
  ...(state === 'complete' && { doneAt: '2026-12-25T07:56:22.908Z' }),
  seq: 22,
});

function render(props: {
  items: Item[];
  status: Thread['status'];
  running?: string[];
  turns?: TurnEntry[];
  threadHost?: string;
}) {
  return act(async () =>
    root.render(
      <RunningCalls.Provider
        value={{ running: new Set(props.running ?? []), stop: () => Promise.resolve() }}
      >
        <Transcript
          items={props.items}
          turns={props.turns}
          whole={!!props.turns}
          cwd="/tmp"
          threadId={threadId}
          threadHost={props.threadHost}
          status={props.status}
          openDocument={vi.fn()}
          fail={vi.fn()}
          fork={vi.fn()}
        />
      </RunningCalls.Provider>,
    ),
  );
}

const summaries = () =>
  [...container.querySelectorAll('.collapsed-updates > summary')].map(
    (summary) => summary.textContent ?? '',
  );
const working = () => container.querySelector('.collapsed-updates[data-active] .shimmer');

describe('Work under way follows what the thread runs', () => {
  it('ends with a quiet turn a peer event started, though the window missed an older call ending', async () => {
    // A thread on a linked computer, shown from the items the window holds, while the window stays open.
    let items = [missedEnd, earlierReply];
    let status: Thread['status'] = 'idle';
    const step = async (item: Item) => {
      items = applyTranscriptEvent(items, { kind: 'item', threadId, item });
      await render({ items, status });
    };
    await render({ items, status });
    await step(peer);
    status = 'running';
    await step(thought('running'));
    expect(summaries().at(-1)).toMatch(/^2 events · Working 20m\d+s$/);
    await step(thought('complete'));
    await step(quietReply('running'));
    await step(quietReply('complete'));
    status = 'idle';
    items = applyTranscriptEvent(items, { kind: 'status', threadId, status });
    await render({ items, status });
    expect(summaries().at(-1)).toBe('2 events · Worked for 10s');
    expect(working()).toBeNull();

    // Opened again: a new view of the same held items.
    await act(async () => root.unmount());
    root = createRoot(container);
    await render({ items, status });
    expect(summaries().at(-1)).toBe('2 events · Worked for 10s');
    expect(working()).toBeNull();
    await act(async () => vi.advanceTimersByTime(5000));
    expect(summaries().at(-1)).toBe('2 events · Worked for 10s');
  });

  it('ends on the thread’s own computer, shown from its rows, though a row still counts a call unfinished', async () => {
    const work: TurnEntry = {
      kind: 'work',
      id: peer.id,
      seq: 20,
      through: 21,
      events: 2,
      startAt: peer.at,
      endAt: '2026-12-25T07:56:22.687Z',
      unfinished: 0,
      lastTool: null,
    };
    const older: TurnEntry = {
      kind: 'work',
      id: missedEnd.id,
      seq: 5,
      through: 5,
      events: 1,
      startAt: missedEnd.at,
      endAt: missedEnd.at,
      unfinished: 1,
      lastTool: 'watch_pr',
    };
    const reply: TurnEntry = {
      kind: 'assistant',
      id: earlierReply.id,
      state: 'complete',
      display: 'reply',
      text: earlierReply.text,
      at: earlierReply.at,
      doneAt: earlierReply.doneAt,
      seq: earlierReply.seq,
    };
    const turns = [older, reply, work];
    await render({ items: [], status: 'running', turns });
    expect(summaries().at(-1)).toMatch(/^2 events · Working 20m\d+s$/);
    await render({ items: [], status: 'idle', turns });
    expect(summaries().at(-1)).toBe('2 events · Worked for 10s');
    expect(working()).toBeNull();
  });

  it('stays under way while the idle thread still runs a call', async () => {
    const call: Item = { ...missedEnd, at: '2026-12-25T08:10:00Z', seq: 30 };
    const items = [earlierReply, peer, thought('complete'), quietReply('complete'), call];
    await render({ items, status: 'idle', running: [call.id] });
    expect(summaries().at(-1)).toMatch(/^3 events · Working 20m\d+s/);
    await render({ items, status: 'idle' });
    expect(working()).toBeNull();
  });
});

describe('A call follows what the thread runs', () => {
  const call: Item = {
    id: 'sleep',
    threadId,
    kind: 'tool',
    state: 'running',
    text: '',
    at: '2026-12-25T02:54:00Z',
    tool: { name: 'bash', arguments: { command: 'sleep 600' } },
    seq: 5,
  };
  const prompt: Item = {
    id: 'go',
    threadId,
    kind: 'user',
    state: 'complete',
    text: 'Watch the rollout.',
    at: '2026-12-25T02:53:00Z',
    seq: 1,
  };
  const items = [prompt, call, { ...earlierReply, at: '2026-12-25T02:55:00Z' }];
  const open = async () => {
    const span = container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
    await act(async () => {
      span.open = true;
      span.dispatchEvent(new Event('toggle'));
    });
    return span;
  };
  const line = () => container.querySelector(`[data-call-id="${call.id}"]`)!;

  it('shows as finished in its open span once the idle thread no longer lists it', async () => {
    await render({ items, status: 'idle' });
    const span = await open();
    expect(line().getAttribute('aria-busy')).toBe('false');
    expect(line().querySelector('.shimmer')).toBeNull();
    const time = line().querySelector('.trace-time')?.textContent ?? '';
    expect(time).not.toBe('5h22m');
    await act(async () => vi.advanceTimersByTime(5000));
    expect(line().querySelector('.trace-time')?.textContent ?? '').toBe(time);
    expect(span.querySelector(':scope > summary')?.textContent).toBe('1 event · ran 1 command');
  });

  it('stays running while the thread lists it or runs a turn', async () => {
    await render({ items, status: 'idle', running: [call.id] });
    await open();
    expect(line().getAttribute('aria-busy')).toBe('true');
    await render({ items, status: 'running' });
    expect(line().getAttribute('aria-busy')).toBe('true');
  });

  it('names a call the window missed the end of once in the debug log, with no content', async () => {
    const debug = vi.spyOn(console, 'debug').mockImplementation(() => {});
    try {
      const logged = () =>
        debug.mock.calls
          .filter(([message]) => String(message).includes('does not list'))
          .map(([, details]) => details);
      // Calls no earlier case named: each is named once per window.
      const old = { ...call, id: 'old' };
      const ends = { ...call, id: 'ends', at: '2026-12-25T08:16:00Z', seq: 6 };
      const shown = [prompt, old, earlierReply, ends];
      await render({ items: shown, status: 'idle', threadHost: 'peer' });
      await act(async () => vi.advanceTimersByTime(59_000));
      expect(logged()).toEqual([]);
      // One ends before the minute is up, as its late event arrives; the other never does.
      await render({
        items: [prompt, old, earlierReply, { ...ends, state: 'complete' }],
        status: 'idle',
        threadHost: 'peer',
      });
      await act(async () => vi.advanceTimersByTime(1_000));
      expect(logged()).toEqual([
        {
          threadId,
          itemId: 'old',
          thread: 'linked',
          msSinceStart: 19_407_000,
          msUnlisted: 60_000,
        },
      ]);
      await render({ items: [...shown], status: 'idle', threadHost: 'peer' });
      await act(async () => vi.advanceTimersByTime(120_000));
      expect(logged().map((details) => (details as { itemId: string }).itemId)).toEqual([
        'old',
        'ends',
      ]);
    } finally {
      debug.mockRestore();
    }
  });
});
