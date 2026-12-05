// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { Transcript } from '../src/ThreadChat';
import { applyTranscriptEvent } from '../src/transcripts';
import type { Item } from '../src/types';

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
  vi.setSystemTime(new Date('2026-10-26T16:55:00Z'));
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

it.each(
  [
    'scratchpad',
    'set_thread_instructions',
    'record_milestone',
    'notify_user',
    'state',
    'read_thread',
    'bash',
  ].flatMap((name) => (['running', 'pending'] as const).map((state) => ({ name, state }))),
)(
  'keeps $state $name and its Updates header live across a later user message until its result',
  async ({ name, state }) => {
    const call: Item = {
      id: 'call',
      threadId: 'thread',
      kind: 'tool',
      state,
      text: '',
      at: '2026-10-26T16:54:00Z',
      tool: { name, arguments: {} },
    };
    let items: Item[] = [
      call,
      {
        id: 'user',
        threadId: 'thread',
        kind: 'user',
        state: 'complete',
        text: 'Next request',
        at: '2026-10-26T16:54:30Z',
      },
    ];
    const render = async () => {
      await act(async () =>
        root.render(
          <Transcript
            items={items}
            cwd="/tmp"
            threadId="thread"
            status="running"
            openDocument={vi.fn()}
            fail={vi.fn()}
            fork={vi.fn()}
          />,
        ),
      );
    };
    await render();
    const span = container.querySelector<HTMLDetailsElement>('.collapsed-updates')!;
    const header = () => span.querySelector(':scope > summary')!;
    expect(header().textContent).toContain('Working 1m');
    expect(header().querySelector('.shimmer')).not.toBeNull();
    await act(async () => {
      span.open = true;
      span.dispatchEvent(new Event('toggle'));
    });
    const step = () => container.querySelector('[data-call-id="call"]')!;
    expect(step().getAttribute('aria-busy')).toBe('true');
    expect(step().querySelector('.shimmer')).not.toBeNull();
    expect(container.querySelector('[data-running-calls="call"]')).not.toBeNull();
    await act(async () => vi.advanceTimersByTime(2000));
    expect(header().textContent).toContain('Working 1m2s');
    if (name !== 'read_thread')
      expect(step().querySelector('.trace-time')?.textContent).toBe('1m2s');
    items = applyTranscriptEvent(items, {
      kind: 'item',
      threadId: 'thread',
      item: {
        ...call,
        state: 'complete',
        doneAt: '2026-10-26T16:55:02Z',
        tool: { ...call.tool!, output: '{}' },
      },
    });
    await render();
    expect(header().textContent).toContain('Worked for 1m2s');
    expect(header().querySelector('.shimmer')).toBeNull();
    expect(span.querySelector('.work-block')).toBeNull();
    expect(step().getAttribute('aria-busy')).toBe('false');
    expect(step().querySelector('.shimmer')).toBeNull();
    expect(container.querySelector('[data-running-calls]')).toBeNull();
  },
);
