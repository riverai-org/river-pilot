// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { AfterTurnRow } from '../src/AfterTurnRow';
import { ThreadPanes } from '../src/ThreadPanes';
import type { PendingSend } from '../src/outbox';
import type { QueuedMessage, Thread } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn(async () => ({})) }));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  // jsdom has no ResizeObserver; the queued message editor sizes its chips with one.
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

const thread = (id: string) => ({ id, title: `Thread ${id}` }) as Thread;

async function renderSplit(focus: (id: string) => void) {
  await act(async () =>
    root.render(
      <ThreadPanes
        panes={[
          { thread: thread('a'), side: 'left', focused: true },
          { thread: thread('b'), side: 'right', focused: false },
        ]}
        ratio={0.5}
        focus={focus}
        close={vi.fn()}
        swap={vi.fn()}
        setRatio={vi.fn()}
        chat={(shown) => <button className="control">{shown.id}</button>}
      />,
    ),
  );
  return (id: string) =>
    container.querySelector<HTMLElement>(`.thread-pane[data-pane-thread="${id}"]`)!;
}

it('names each pane’s warp ahead of its title, and nothing for a thread outside every warp', async () => {
  const warp = { id: 'jev', name: 'JEV', color: 1 };
  await act(async () =>
    root.render(
      <ThreadPanes
        panes={[
          { thread: thread('a'), side: 'left', focused: true, warp },
          { thread: thread('b'), side: 'right', focused: false },
        ]}
        ratio={0.5}
        focus={vi.fn()}
        close={vi.fn()}
        swap={vi.fn()}
        setRatio={vi.fn()}
        chat={(shown) => <button className="control">{shown.id}</button>}
      />,
    ),
  );
  const bar = (id: string) =>
    container.querySelector(`.thread-pane[data-pane-thread="${id}"] .split-pane-bar`)!;
  const named = bar('a').querySelector('.title-warp')!;
  expect(named.textContent).toBe('JEV');
  // The name comes first, so it stays in view when a long title is cut short.
  expect(
    named.compareDocumentPosition(bar('a').querySelector('.split-pane-title')!) &
      Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  expect(bar('a').querySelector('.split-pane-title')!.textContent).toBe('Thread a');
  expect(bar('b').querySelector('.title-warp, .title-warp-separator')).toBeNull();
  expect(bar('b').querySelector('.split-pane-title')!.textContent).toBe('Thread b');
});

it('focuses the other pane on a press or a Tab into it, never on focus moved by code', async () => {
  const focus = vi.fn();
  const pane = await renderSplit(focus);
  const control = pane('b').querySelector<HTMLElement>('.control')!;
  await act(async () => control.focus());
  expect(focus).not.toHaveBeenCalled();
  await act(async () => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true }));
    pane('a').querySelector<HTMLElement>('.control')!.focus();
    control.focus();
  });
  expect(focus).toHaveBeenCalledExactlyOnceWith('b');
  focus.mockClear();
  await act(async () => {
    pane('b')
      .querySelector('[aria-label="Swap sides"]')!
      .dispatchEvent(new MouseEvent('click', { bubbles: true }));
  });
  expect(focus).not.toHaveBeenCalled();
  await act(async () => {
    control.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  });
  expect(focus).toHaveBeenCalledExactlyOnceWith('b');
});

it('opens a queued message editor without the keyboard in an unfocused pane', async () => {
  const message = {
    item: { id: 'm', kind: 'user', text: 'later', threadId: 'b' },
    state: 'queued',
    delivery: 'queue',
  } as unknown as PendingSend;
  const held = { id: 'm', threadId: 'b', state: 'editing' } as unknown as QueuedMessage;
  const editor = () =>
    container.querySelector<HTMLTextAreaElement>('[aria-label="Message sent after this turn"]');
  for (const takeFocus of [false, true]) {
    await act(async () =>
      root.render(
        <ul key={String(takeFocus)}>
          <AfterTurnRow
            thread={{ id: 'b' }}
            message={message}
            held={held}
            fail={vi.fn()}
            takeFocus={takeFocus}
          />
        </ul>,
      ),
    );
    expect(editor()).not.toBeNull();
    expect(document.activeElement === editor()).toBe(takeFocus);
  }
});

function pointer(type: string, clientX: number, pointerId = 1) {
  const event = new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX });
  Object.defineProperties(event, {
    pointerId: { value: pointerId },
    isPrimary: { value: true },
  });
  return event;
}

it('marks the split divider as dragging during a pointer resize and cleans up on end or unmount', async () => {
  await renderSplit(vi.fn());
  const divider = container.querySelector<HTMLElement>('.split-divider')!;
  divider.setPointerCapture = () => {};
  divider.hasPointerCapture = () => false;
  divider.releasePointerCapture = () => {};

  for (const end of ['pointerup', 'pointercancel', 'blur', 'lostpointercapture'] as const) {
    await act(async () => {
      divider.dispatchEvent(pointer('pointerdown', 400));
    });
    expect(divider.hasAttribute('data-dragging')).toBe(true);
    expect(document.body.classList.contains('resizing')).toBe(true);

    await act(async () => {
      if (end === 'blur') window.dispatchEvent(new Event('blur'));
      else if (end === 'lostpointercapture') divider.dispatchEvent(pointer(end, 420));
      else window.dispatchEvent(pointer(end, 420));
    });
    expect(divider.hasAttribute('data-dragging')).toBe(false);
    expect(document.body.classList.contains('resizing')).toBe(false);
  }

  // Closing the split mid-drag removes the resize shield and clears dragging state cleanly.
  await act(async () => {
    divider.dispatchEvent(pointer('pointerdown', 400));
  });
  expect(divider.hasAttribute('data-dragging')).toBe(true);
  await act(async () =>
    root.render(
      <ThreadPanes
        panes={[{ thread: thread('a'), focused: true }]}
        ratio={0.5}
        focus={vi.fn()}
        close={vi.fn()}
        swap={vi.fn()}
        setRatio={vi.fn()}
        chat={(shown) => <button className="control">{shown.id}</button>}
      />,
    ),
  );
  expect(document.body.classList.contains('resizing')).toBe(false);
  expect(document.querySelector('.resize-shield')).toBeNull();
});
