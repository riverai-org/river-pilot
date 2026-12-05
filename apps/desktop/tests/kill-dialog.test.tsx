// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { KillDialog } from '../src/KillDialog';

let container: HTMLDivElement;
let root: Root;
const choose = vi.fn();
const close = vi.fn();

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  HTMLDialogElement.prototype.showModal = vi.fn();
  HTMLDialogElement.prototype.close = vi.fn();
  choose.mockClear();
  close.mockClear();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  act(() =>
    root.render(
      <KillDialog thread={{ id: 't1', title: 'Long build' }} choose={choose} close={close} />,
    ),
  );
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const button = (name: string) => {
  const found = [...container.querySelectorAll('button')].find((b) => b.textContent === name);
  if (!found) throw new Error(`no ${name} button`);
  return found;
};

it('opens as a modal naming the thread', () => {
  expect(HTMLDialogElement.prototype.showModal).toHaveBeenCalled();
  expect(container.textContent).toContain('Long build');
});

it('Kill thread leaves the tools to the session', () => {
  act(() => button('Kill thread').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith({ tools: false });
  expect(close).not.toHaveBeenCalled();
});

it('Kill thread and tools asks for the tools too', () => {
  act(() => button('Kill thread and tools').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith({ tools: true });
});

it('Cancel and Escape close without killing', () => {
  act(() => button('Cancel').click());
  act(() => {
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  });
  expect(close).toHaveBeenCalledTimes(2);
  expect(choose).not.toHaveBeenCalled();
});
