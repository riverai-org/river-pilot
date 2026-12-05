// @vitest-environment jsdom
import { act, createElement } from 'react';
import { createRoot } from 'react-dom/client';
import { describe, expect, it, vi } from 'vitest';
import { StatusSlot, slotStatus } from '../src/StatusSlot';
import type { Item, Thread } from '../src/types';

const item = (kind: Item['kind'], state: Item['state'] = 'complete'): Item => ({
  id: kind,
  threadId: 'thread',
  kind,
  state,
  text: 'Text',
});

const slot = (
  status: Thread['status'],
  items: Item[],
  options: Partial<{ compacting: boolean; retry: boolean; sending: boolean; waits: boolean }> = {},
) =>
  slotStatus({
    status,
    items,
    compacting: false,
    retry: false,
    sending: false,
    waits: false,
    ...options,
  });

describe('status slot', () => {
  it('walks a delegating thread through send, Working, reply, and Waiting on', () => {
    const settled = [item('user'), item('assistant')];
    expect(slot('delegating', settled, { waits: true })).toBe('waits');
    expect(slot('delegating', settled, { waits: true, sending: true })).toBe('working');
    expect(slot('running', settled, { waits: true, sending: true })).toBe('working');
    expect(slot('running', [...settled, item('user')], { waits: true })).toBe('working');
    expect(slot('running', [...settled, item('user'), item('assistant')], { waits: true })).toBe(
      'none',
    );
    expect(slot('delegating', [...settled, item('user'), item('assistant')], { waits: true })).toBe(
      'waits',
    );
  });

  it('shows Working from the optimistic send of an idle thread', () => {
    expect(slot('idle', [item('assistant')])).toBe('none');
    expect(slot('idle', [item('assistant')], { sending: true })).toBe('working');
    expect(slot('failed', [item('error')], { sending: true })).toBe('working');
  });

  it('leaves a steer into active work to the work row', () => {
    expect(slot('running', [item('user'), item('tool', 'running')], { sending: true })).toBe(
      'none',
    );
  });

  it.each(['reasoning', 'tool', 'compaction', 'assistant'] as const)(
    'shows nothing after %s finishes in a running turn',
    (kind) => {
      expect(slot('running', [item(kind)])).toBe('none');
    },
  );

  it('shows waiting states even after a reply', () => {
    expect(slot('waiting', [item('assistant')])).toBe('answer');
    expect(slot('delegating', [item('assistant')])).toBe('delegating');
    expect(slot('waiting', [item('question', 'pending')])).toBe('none');
  });

  it('shows compaction and retries over running tools, only while running', () => {
    const items = [item('tool', 'running')];
    expect(slot('running', items, { compacting: true })).toBe('compacting');
    expect(slot('running', items, { retry: true })).toBe('retry');
    expect(slot('running', items)).toBe('none');
    expect(slot('idle', items, { compacting: true })).toBe('none');
  });
});

describe('status slot height', () => {
  it('animates every resize from the height it last settled at', async () => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    let resized = () => {};
    vi.stubGlobal(
      'ResizeObserver',
      class {
        constructor(callback: () => void) {
          resized = callback;
        }
        observe() {}
        disconnect() {}
      },
    );
    vi.stubGlobal('matchMedia', () => ({ matches: false }));
    let height = 26;
    vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockImplementation(() => height);
    const animations: { from: string; to: string; animation: { playState: string } }[] = [];
    HTMLElement.prototype.animate = function (keyframes: Keyframe[]) {
      const animation = { playState: 'running', cancel: vi.fn(), onfinish: null, oncancel: null };
      animations.push({
        from: String(keyframes[0].height),
        to: String(keyframes[1].height),
        animation,
      });
      return animation as unknown as Animation;
    };
    const container = document.createElement('div');
    const root = createRoot(container);
    try {
      await act(async () =>
        root.render(
          createElement(StatusSlot, { status: 'waits', timing: null, children: 'Waiting on' }),
        ),
      );
      height = 120;
      resized();
      animations[0].animation.playState = 'finished';
      height = 26;
      resized();
      expect(animations.map(({ from, to }) => [from, to])).toEqual([
        ['26px', '120px'],
        ['120px', '26px'],
      ]);
    } finally {
      await act(async () => root.unmount());
      vi.restoreAllMocks();
      vi.unstubAllGlobals();
    }
  });
});
