// @vitest-environment jsdom
import { act, createRef, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { starters, ThreadStarters } from '../src/ThreadStarters';

let container: HTMLDivElement;
let root: Root;
const composer = createRef<HTMLTextAreaElement>();

/** The starters over a composer, as a thread with no messages holds them. */
function Chat({ locked = false }: { locked?: boolean }) {
  const [draft, setDraft] = useState('');
  return (
    <>
      <ThreadStarters cwd="/tmp/project" draft={draft} fill={setDraft} locked={locked} />
      <textarea ref={composer} value={draft} onChange={(event) => setDraft(event.target.value)} />
    </>
  );
}

/** Whether the page let the key through to type. */
const press = (key: string, init: KeyboardEventInit = {}) =>
  act(async () =>
    (document.activeElement ?? document.body).dispatchEvent(
      new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init }),
    ),
  );

const buttons = () => [...container.querySelectorAll<HTMLButtonElement>('button')];

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

it('offers no keys: a digit is never a starter, wherever focus is', async () => {
  await act(async () => root.render(<Chat />));
  expect(container.querySelector('kbd')).toBeNull();
  // With focus on nothing, in the composer, or after leaving it.
  for (const key of ['1', '2', '3']) expect(await press(key)).toBe(true);
  await act(async () => composer.current!.focus());
  for (const key of ['1', '2', '3']) expect(await press(key)).toBe(true);
  await act(async () => composer.current!.blur());
  expect(container.querySelector('kbd')).toBeNull();
  expect(await press('2')).toBe(true);
  expect(composer.current!.value).toBe('');
  expect(buttons().every((button) => !button.disabled)).toBe(true);
});

it('swaps one starter for another, and never replaces what the user wrote', async () => {
  await act(async () => root.render(<Chat />));
  await act(async () => buttons()[0].click());
  expect(composer.current!.value).toBe(starters[0].prompt);
  await act(async () => buttons()[2].click());
  expect(composer.current!.value).toBe(starters[2].prompt);
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      composer.current,
      `${starters[2].prompt} Start with src.`,
    );
    composer.current!.dispatchEvent(new Event('input', { bubbles: true }));
  });
  expect(buttons().every((button) => button.disabled)).toBe(true);
});

it('offers nothing to click while the composer takes no input', async () => {
  await act(async () => root.render(<Chat locked />));
  expect(buttons().every((button) => button.disabled)).toBe(true);
});
