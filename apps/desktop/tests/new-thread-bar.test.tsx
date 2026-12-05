// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { NewThreadBar, startThreadWith } from '../src/NewThreadBar';

let container: HTMLElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  container = document.body.appendChild(document.createElement('div'));
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const box = () => container.querySelector('textarea')!;
const send = () => container.querySelector<HTMLButtonElement>('[aria-label="Send"]')!;

async function type(text: string) {
  const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  await act(async () => {
    set.call(box(), text);
    box().dispatchEvent(new Event('input', { bubbles: true }));
  });
}

const enter = (init: KeyboardEventInit = {}) =>
  act(async () => {
    box().dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true, ...init }),
    );
  });

test('Enter starts a thread with the message, and the box empties once it has', async () => {
  const start = vi.fn(async () => true);
  await act(async () => root.render(<NewThreadBar start={start} fail={vi.fn()} />));
  expect(document.activeElement).toBe(box());
  expect(send().disabled).toBe(true);
  await type('Fix the rounding bug');
  await enter({ shiftKey: true });
  expect(start).not.toHaveBeenCalled();
  await enter();
  expect(start).toHaveBeenCalledExactlyOnceWith('Fix the rounding bug');
  expect(box().value).toBe('');
});

test('the message stays when no thread was started, or when starting failed', async () => {
  const fail = vi.fn();
  const start = vi
    .fn<(prompt: string) => Promise<boolean>>()
    .mockResolvedValueOnce(false)
    .mockRejectedValueOnce(new Error('host refused'));
  await act(async () => root.render(<NewThreadBar start={start} fail={fail} />));
  await type('Add a third station');
  await act(async () => send().click());
  expect(box().value).toBe('Add a third station');
  expect(fail).not.toHaveBeenCalled();
  await act(async () => send().click());
  expect(box().value).toBe('Add a third station');
  expect(fail).toHaveBeenCalledOnce();
  expect(send().disabled).toBe(false);
});

test('a second Enter while the thread is being created starts nothing more', async () => {
  let finish!: (started: boolean) => void;
  const start = vi.fn(() => new Promise<boolean>((resolve) => (finish = resolve)));
  await act(async () => root.render(<NewThreadBar start={start} fail={vi.fn()} />));
  await type('Explain extrema()');
  await enter();
  await enter();
  expect(start).toHaveBeenCalledOnce();
  await act(async () => finish(true));
  expect(box().value).toBe('');
});

test('a send that fails after the thread exists leaves the prompt in that thread', async () => {
  const kept: [string, string][] = [];
  const steps = {
    create: async () => 'new-thread',
    send: vi.fn(async () => {
      throw new Error('the link dropped');
    }),
    keep: (threadId: string, prompt: string) => kept.push([threadId, prompt]),
  };
  await expect(startThreadWith('Fix the build', steps)).rejects.toThrow('the link dropped');
  expect(steps.send).toHaveBeenCalledWith('new-thread', 'Fix the build');
  expect(kept).toEqual([['new-thread', 'Fix the build']]);
});

test('no thread made keeps the prompt in the box, and a sent one moves nowhere', async () => {
  const keep = vi.fn();
  const send = vi.fn(async () => {});
  expect(await startThreadWith('Hi', { create: async () => undefined, send, keep })).toBe(false);
  expect(send).not.toHaveBeenCalled();
  expect(await startThreadWith('Hi', { create: async () => 't', send, keep })).toBe(true);
  expect(keep).not.toHaveBeenCalled();
});
