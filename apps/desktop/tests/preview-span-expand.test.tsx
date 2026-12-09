// @vitest-environment jsdom
import { act, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { Transcript } from '../src/ThreadChat';
import type { TurnEntry } from '../src/transcriptView';
import type { Item } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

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
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const ask: Item = { id: 'ask', threadId: 'thread', kind: 'user', state: 'complete', text: 'Go' };
const call: Item = {
  id: 'call',
  threadId: 'thread',
  kind: 'tool',
  state: 'complete',
  text: '',
  at: '2026-12-09T17:00:00.000Z',
  doneAt: '2026-12-09T17:00:16.000Z',
  tool: { name: 'bash', arguments: { command: 'printf preview-call' }, output: 'done' },
};
const reply: Item = {
  id: 'reply',
  threadId: 'thread',
  kind: 'assistant',
  state: 'complete',
  text: 'Done.',
};
const turns: TurnEntry[] = [
  { ...ask, seq: 1 },
  {
    kind: 'work',
    id: 'call',
    seq: 2,
    through: 2,
    events: 1,
    startAt: call.at,
    endAt: call.doneAt,
    unfinished: 0,
    lastTool: 'bash',
  },
  { ...reply, seq: 3 },
];

function show(items: Item[], preview?: readonly TurnEntry[]) {
  return act(async () =>
    root.render(
      <Transcript
        items={items}
        turns={preview}
        cwd="/repo"
        threadId="thread"
        status="idle"
        openDocument={vi.fn()}
        fail={vi.fn()}
        fork={undefined}
      />,
    ),
  );
}

const span = () => container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;

async function click(details: HTMLDetailsElement) {
  await act(async () => {
    details.querySelector('summary')!.click();
    await new Promise((resolve) => setTimeout(resolve));
  });
}

it('opens a turns-preview span on click and shows its work once the items load', async () => {
  await show([], turns);
  expect(span().open).toBe(false);

  await click(span());
  expect(span().open).toBe(true);
  expect(span().querySelector('.work-content [role="status"]')?.textContent).toBe(
    'Loading events…',
  );

  await show([ask, call, reply]);
  expect(span().open).toBe(true);
  expect(span().querySelector('.work-content')?.textContent).toContain('printf preview-call');
});

it('opens the loaded span holding a clicked preview span that turns rows split at 64 items', async () => {
  const calls = Array.from({ length: 70 }, (_, index): Item => ({
    ...call,
    id: `split-${index}`,
    tool: { name: 'bash', arguments: { command: `printf split-${index}` }, output: 'done' },
  }));
  const work = (first: number, events: number): TurnEntry => ({
    kind: 'work',
    id: `split-${first}`,
    seq: 2 + first,
    through: 1 + first + events,
    events,
    startAt: call.at,
    endAt: call.doneAt,
    unfinished: 0,
    lastTool: 'bash',
  });
  await show([], [{ ...ask, seq: 1 }, work(0, 64), work(64, 6), { ...reply, seq: 72 }]);
  const previews = container.querySelectorAll<HTMLDetailsElement>('.collapsed-updates');
  expect(previews).toHaveLength(2);

  await click(previews[1]);
  expect(previews[1].open).toBe(true);

  await show([ask, ...calls, reply]);
  expect(container.querySelectorAll('.collapsed-updates')).toHaveLength(1);
  expect(span().open).toBe(true);
  expect(span().querySelector('.work-content')?.textContent).toContain('printf split-69');
});

it('opens the loaded work span after a brief card that led a clicked preview span', async () => {
  const brief: Item = {
    ...call,
    id: 'brief',
    seq: 2,
    tool: {
      name: 'create_brief',
      arguments: {},
      output: JSON.stringify({ id: 'brief-1', title: 'Findings', summary: 'What we found' }),
    },
  };
  const bash: Item = { ...call, id: 'after-brief', seq: 3 };
  await show(
    [],
    [
      { ...ask, seq: 1 },
      {
        kind: 'work',
        id: 'brief',
        seq: 2,
        through: 3,
        events: 2,
        startAt: call.at,
        endAt: call.doneAt,
        unfinished: 0,
        lastTool: 'bash',
      },
      { ...reply, seq: 4 },
    ],
  );
  await click(span());

  await show([{ ...ask, seq: 1 }, brief, bash, { ...reply, seq: 4 }]);
  expect(container.querySelectorAll('.collapsed-updates')).toHaveLength(1);
  expect(span().open).toBe(true);
  expect(span().querySelector('.work-content')?.textContent).toContain('printf preview-call');
});

it("keeps a preview span's expansion to its own transcript when a fork shares its item ids", async () => {
  const pane = (threadId: string, items: Item[], preview?: readonly TurnEntry[]) => (
    <div data-pane={threadId}>
      <Transcript
        items={items.map((item) => ({ ...item, threadId }))}
        turns={preview}
        cwd="/repo"
        threadId={threadId}
        status="idle"
        openDocument={vi.fn()}
        fail={vi.fn()}
        fork={undefined}
      />
    </div>
  );
  const panes = (source: ReactNode, fork: ReactNode) =>
    act(async () =>
      root.render(
        <>
          {source}
          {fork}
        </>,
      ),
    );
  const spanIn = (threadId: string) =>
    container.querySelector<HTMLDetailsElement>(`[data-pane="${threadId}"] .collapsed-updates`)!;

  await panes(pane('source', [], turns), pane('fork', [], turns));
  await click(spanIn('source'));
  expect(spanIn('source').open).toBe(true);

  await panes(pane('source', [], turns), pane('fork', [ask, call, reply]));
  expect(spanIn('fork').open).toBe(false);

  await panes(pane('source', [ask, call, reply]), pane('fork', [ask, call, reply]));
  expect(spanIn('source').open).toBe(true);
  expect(spanIn('fork').open).toBe(false);
});
