// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import {
  anchorFor,
  departure,
  PlacementConfirm,
  standingSubthreads,
  type Departure,
} from '../src/PlacementConfirm';
import { placeBeside } from '../src/placement';
import type { Thread } from '../src/types';

let container: HTMLDivElement;
let root: Root;
const close = vi.fn();

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  close.mockClear();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  document.body.replaceChildren();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const rect = (left: number, top: number, width: number, height: number) =>
  new DOMRect(left, top, width, height);

function show(
  asked: Departure,
  move: () => Promise<unknown>,
  {
    persistent = true,
    subthreads = [] as string[],
    anchor = undefined as DOMRect | undefined,
    returnFocus = undefined as Element | undefined,
  } = {},
) {
  act(() =>
    root.render(
      <PlacementConfirm
        thread={{ title: 'Inbox Watcher', persistent: persistent ? { tickSecs: 3600 } : null }}
        departure={asked}
        subthreads={subthreads}
        anchor={anchor}
        returnFocus={returnFocus}
        move={move}
        close={close}
      />,
    ),
  );
}

const popover = () => document.querySelector<HTMLElement>('.placement-confirm');

const button = (name: string) => {
  const found = [...document.querySelectorAll('button')].find((b) => b.textContent === name);
  if (!found) throw new Error(`no ${name} button`);
  return found;
};

/** Presses a key on `target`, as a browser sends it; the event says whether the window took it. */
const key = (target: Element, init: KeyboardEventInit) => {
  const event = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init });
  act(() => {
    target.dispatchEvent(event);
  });
  return event;
};

it.each([
  { persistent: true, from: 'active', to: 'retired', asks: 'retired' },
  { persistent: true, from: 'active', to: 'backlog', asks: 'backlog' },
  { persistent: true, from: 'active', to: 'finished', asks: 'finished' },
  { persistent: true, from: 'backlog', to: 'retired', asks: 'retired' },
  { persistent: true, from: 'backlog', to: 'finished', asks: 'finished' },
  { persistent: true, from: 'backlog', to: 'active', asks: undefined },
  { persistent: true, from: 'backlog', to: 'backlog', asks: undefined },
  // A retired thread does not tick, so moving it anywhere stops nothing.
  { persistent: true, from: 'retired', to: 'backlog', asks: undefined },
  { persistent: true, from: 'retired', to: 'finished', asks: undefined },
  { persistent: false, from: 'active', to: 'retired', asks: undefined },
  { persistent: false, from: 'active', to: 'backlog', asks: undefined },
  { persistent: false, from: 'active', to: 'finished', asks: undefined },
] as const)(
  'persistent $persistent, $from to $to: asks $asks',
  ({ persistent, from, to, asks }) => {
    const thread = { persistent: persistent ? { tickSecs: 3600 } : undefined, placement: from };
    expect(departure(thread, to)).toBe(asks);
  },
);

it.each([
  { persistent: false, from: 'active', to: 'retired', asks: 'retired' },
  { persistent: false, from: 'backlog', to: 'retired', asks: 'retired' },
  { persistent: true, from: 'active', to: 'retired', asks: 'retired' },
  // Backlog takes the subthreads out of Active with it too.
  { persistent: false, from: 'active', to: 'backlog', asks: 'backlog' },
  { persistent: true, from: 'active', to: 'backlog', asks: 'backlog' },
  { persistent: false, from: 'backlog', to: 'backlog', asks: undefined },
  // Mark finished retires only the thread itself.
  { persistent: false, from: 'active', to: 'finished', asks: undefined },
  { persistent: false, from: 'retired', to: 'retired', asks: undefined },
  { persistent: false, from: 'backlog', to: 'active', asks: undefined },
] as const)(
  'with a persistent subthread, persistent $persistent, $from to $to: asks $asks',
  ({ persistent, from, to, asks }) => {
    const thread = { persistent: persistent ? { tickSecs: 3600 } : undefined, placement: from };
    expect(departure(thread, to, ['Janitor'])).toBe(asks);
  },
);

it('the standing subthreads are the persistent, unretired threads anywhere under the thread', () => {
  const row = (id: string, patch: Partial<Thread>) => ({ id, title: id, ...patch }) as Thread;
  const threads = [
    row('lead', { placement: 'active', persistent: { tickSecs: 3600 } }),
    row('captain', { placement: 'active', parent: 'lead', persistent: { tickSecs: 1800 } }),
    row('worker', { placement: 'active', parent: 'captain' }),
    row('watcher', { placement: 'active', parent: 'worker', persistent: { tickSecs: 600 } }),
    row('finished', { placement: 'retired', parent: 'lead', persistent: { tickSecs: 600 } }),
    row('elsewhere', { placement: 'active', persistent: { tickSecs: 600 } }),
  ];
  expect(standingSubthreads(threads, 'lead').map((thread) => thread.id)).toEqual([
    'captain',
    'watcher',
  ]);
  expect(standingSubthreads(threads, 'elsewhere')).toEqual([]);
});

it('a persistence the host cleared to null does not ask', () => {
  expect(departure({ persistent: null, placement: 'active' }, 'retired')).toBeUndefined();
});

const view = { width: 1200, height: 800 };
const size = { width: 240, height: 90 };

it.each([
  {
    where: 'with room on the right: beside the control, level with it',
    anchor: rect(200, 300, 20, 20),
    at: { left: 228, top: 265, side: 'right', caret: 45 },
  },
  {
    where: 'at the top of the window: to the right, kept inside, the pointer still on the control',
    anchor: rect(200, 4, 20, 20),
    at: { left: 228, top: 8, side: 'right', caret: 16 },
  },
  {
    where: 'near the right edge: below the control, kept inside, the pointer on it',
    anchor: rect(1170, 10, 20, 20),
    at: { left: 952, top: 38, side: 'below', caret: 224 },
  },
  {
    where: 'near the bottom right corner: above the control',
    anchor: rect(1170, 760, 20, 20),
    at: { left: 952, top: 662, side: 'above', caret: 224 },
  },
  {
    where: 'with no control on screen: in the middle of the window',
    anchor: undefined,
    at: { left: 480, top: 355, side: 'center', caret: 0 },
  },
])('placeBeside $where', ({ anchor, at }) => {
  expect(placeBeside(size, anchor, view)).toEqual(at);
});

it('a window made smaller than where the control was measured keeps the popover inside it', () => {
  // Above a control measured at the bottom right of an 800 px window, now 600 px tall.
  expect(placeBeside(size, rect(1170, 760, 20, 20), { width: 1200, height: 600 })).toEqual({
    left: 952,
    top: 502,
    side: 'above',
    caret: 224,
  });
});

it('anchorFor points at the control that asked while it shows, else at the thread’s row in view', () => {
  const nav = document.createElement('nav');
  const row = document.createElement('div');
  row.className = 'thread-row';
  row.dataset.thread = 't1';
  const control = document.createElement('button');
  nav.append(row);
  document.body.append(nav, control);
  const rects = new Map<Element, DOMRect>([
    [nav, rect(0, 40, 260, 700)],
    [row, rect(0, 100, 260, 30)],
    [control, rect(600, 10, 24, 24)],
  ]);
  vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (this: Element) {
    return rects.get(this) ?? rect(0, 0, 0, 0);
  });
  expect(anchorFor(control, 't1')).toEqual(rect(600, 10, 24, 24));
  // A control that went away, as a closed menu's item does: the row.
  control.remove();
  expect(anchorFor(control, 't1')).toEqual(rect(0, 100, 260, 30));
  expect(anchorFor(undefined, 't1')).toEqual(rect(0, 100, 260, 30));
  // A row scrolled out of the list is not in view: the middle of the window.
  rects.set(row, rect(0, 900, 260, 30));
  expect(anchorFor(undefined, 't1')).toBeUndefined();
  expect(anchorFor(undefined, 'other')).toBeUndefined();
});

it('opens beside the control, naming the move and the thread, with Cancel focused', () => {
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue(rect(0, 0, 240, 90));
  show('retired', vi.fn(), { anchor: rect(200, 300, 20, 20) });
  const box = popover()!;
  // It is not inside the tree it was rendered from, so nothing clips it.
  expect(container.contains(box)).toBe(false);
  expect(box.getAttribute('role')).toBe('dialog');
  expect(box.dataset.side).toBe('right');
  expect(box.style.left).toBe('228px');
  expect(box.style.top).toBe('265px');
  const title = document.getElementById(box.getAttribute('aria-labelledby')!)!;
  expect(title.textContent).toBe('Retire Inbox Watcher?');
  const description = document.getElementById(box.getAttribute('aria-describedby')!)!;
  expect(description.textContent).toContain('stops waking itself');
  expect(document.activeElement).toBe(button('Cancel'));
  expect(button('Retire').className).toContain('danger');
});

it('Backlog says the thread keeps waking itself and names the way to stop it', () => {
  show('backlog', vi.fn());
  expect(popover()!.textContent).toContain('keeps waking itself');
  expect(popover()!.textContent).toContain('Stop persisting');
  expect(button('Move to Backlog').className).not.toContain('danger');
});

it('Mark finished names its own action', () => {
  show('finished', vi.fn());
  expect(popover()!.textContent).toContain('Mark finished Inbox Watcher?');
  expect(button('Mark finished').className).toContain('danger');
});

it('a thread that does not persist names only the persistent subthreads that retire with it', () => {
  show('retired', vi.fn(), { persistent: false, subthreads: ['Janitor', 'Captain'] });
  const line = document.querySelector<HTMLElement>('.placement-confirm-subthreads')!;
  expect(line.textContent).toBe('2 persistent subthreads retire with it: Janitor, Captain');
  // The line is cut to the popover's width; the full list is on hover.
  expect(line.title).toBe('Janitor, Captain');
  expect(popover()!.textContent).not.toContain('Persistence turns off');
});

it('a Backlog move names the persistent subthreads that move with it, and that they keep waking', () => {
  show('backlog', vi.fn(), { persistent: false, subthreads: ['Janitor', 'Captain'] });
  expect(popover()!.textContent).toContain(
    '2 persistent subthreads move with it and keep waking themselves: Janitor, Captain',
  );
  show('backlog', vi.fn(), { subthreads: ['Janitor'] });
  expect(popover()!.textContent).toContain('It keeps waking itself');
  expect(popover()!.textContent).toContain(
    'Its persistent subthread moves with it and keeps waking itself: Janitor',
  );
});

it('a persistent thread says its own change and its subthread’s', () => {
  show('retired', vi.fn(), { subthreads: ['Janitor'] });
  expect(popover()!.textContent).toContain('Persistence turns off');
  expect(popover()!.textContent).toContain('Its persistent subthread retires with it: Janitor');
});

it.each(['retired', 'backlog', 'finished'] as const)(
  'Cancel, Escape, and a click outside close a %s move without making it',
  (asked) => {
    const move = vi.fn(async () => {});
    show(asked, move);
    act(() => button('Cancel').click());
    key(document.body, { key: 'Escape' });
    act(() => document.body.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true })));
    expect(close).toHaveBeenCalledTimes(3);
    expect(move).not.toHaveBeenCalled();
  },
);

it('a click inside the popover does not close it', () => {
  show('retired', vi.fn());
  act(() => popover()!.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true })));
  expect(close).not.toHaveBeenCalled();
});

it('Tab and Shift+Tab stay on its two buttons', () => {
  show('retired', vi.fn());
  key(document.activeElement!, { key: 'Tab' });
  expect(document.activeElement).toBe(button('Retire'));
  key(document.activeElement!, { key: 'Tab' });
  expect(document.activeElement).toBe(button('Cancel'));
  key(document.activeElement!, { key: 'Tab', shiftKey: true });
  expect(document.activeElement).toBe(button('Retire'));
});

it('focus goes back to the control it is given once it closes, if that is still there', () => {
  const before = document.createElement('button');
  document.body.append(before);
  show('retired', vi.fn(), { returnFocus: before });
  expect(document.activeElement).toBe(button('Cancel'));
  act(() => root.render(null));
  expect(document.activeElement).toBe(before);

  show('retired', vi.fn(), { returnFocus: before });
  before.remove();
  act(() => root.render(null));
  expect(document.activeElement).not.toBe(before);
});

it('the confirm button makes the move once, then closes', async () => {
  let made!: () => void;
  const move = vi.fn(() => new Promise<void>((resolve) => (made = resolve)));
  show('retired', move);
  act(() => button('Retire').click());
  expect(move).toHaveBeenCalledOnce();
  // While the move is made the buttons wait, and Escape and a click outside do not close.
  expect(button('Retiring…').disabled).toBe(true);
  expect(button('Cancel').disabled).toBe(true);
  key(document.body, { key: 'Escape' });
  act(() => document.body.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true })));
  expect(close).not.toHaveBeenCalled();
  await act(async () => made());
  expect(close).toHaveBeenCalledOnce();
});

it('while a move waits, focus and Tab stay in the popover; a refusal gives focus back to Cancel', async () => {
  let refuse!: (error: Error) => void;
  const move = vi.fn(() => new Promise<void>((_, reject) => (refuse = reject)));
  show('finished', move);
  key(document.activeElement!, { key: 'Tab' });
  act(() => button('Mark finished').click());
  expect(button('Finishing…').disabled).toBe(true);
  expect(document.activeElement).toBe(popover());
  expect(popover()!.getAttribute('aria-busy')).toBe('true');
  // The browser's own Tab, which would leave the popover, is held back.
  expect(key(document.activeElement!, { key: 'Tab' }).defaultPrevented).toBe(true);
  expect(document.activeElement).toBe(popover());
  expect(key(document.activeElement!, { key: 'Tab', shiftKey: true }).defaultPrevented).toBe(true);
  expect(document.activeElement).toBe(popover());

  await act(async () => refuse(new Error('Delegated thread still has running work')));
  expect(popover()!.querySelector('[role="alert"]')!.textContent).toContain('running work');
  expect(document.activeElement).toBe(button('Cancel'));
  key(document.activeElement!, { key: 'Tab' });
  expect(document.activeElement).toBe(button('Mark finished'));

  // A second refusal of the same words gives focus back to Cancel again.
  act(() => button('Mark finished').click());
  await act(async () => refuse(new Error('Delegated thread still has running work')));
  expect(document.activeElement).toBe(button('Cancel'));
});

it('a refused move says why in the popover and leaves it open', async () => {
  const move = vi.fn(async () => {
    throw new Error('This thread has an unsent message or draft.');
  });
  show('retired', move);
  await act(async () => button('Retire').click());
  expect(close).not.toHaveBeenCalled();
  expect(popover()!.querySelector('[role="alert"]')!.textContent).toContain('unsent message');
  expect(button('Retire').disabled).toBe(false);
});
