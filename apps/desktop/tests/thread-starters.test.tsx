// @vitest-environment jsdom
import { act, createRef, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { starters, ThreadStarters } from '../src/ThreadStarters';

let container: HTMLDivElement;
let root: Root;
const composer = createRef<HTMLTextAreaElement>();

/** The starters over a composer, as a thread with no messages holds them. */
function Chat({ focused = true, locked = false }: { focused?: boolean; locked?: boolean }) {
  const [draft, setDraft] = useState('');
  return (
    <>
      <ThreadStarters
        cwd="/tmp/project"
        draft={draft}
        fill={setDraft}
        focused={focused}
        locked={locked}
      />
      <textarea ref={composer} value={draft} onChange={(event) => setDraft(event.target.value)} />
      <input aria-label="Elsewhere" />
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

it('fills the empty composer from a digit pressed with focus on nothing', async () => {
  await act(async () => root.render(<Chat />));
  expect(container.querySelectorAll('kbd')).toHaveLength(3);
  expect(await press('2')).toBe(false);
  expect(composer.current!.value).toBe(starters[1].prompt);
  // The composer holds text now, so the keys are off.
  expect(await press('1')).toBe(true);
  expect(composer.current!.value).toBe(starters[1].prompt);
});

it('lets a digit in the focused composer be typed, and offers no key there', async () => {
  await act(async () => root.render(<Chat />));
  await act(async () => composer.current!.focus());
  expect(container.querySelector('kbd')).toBeNull();
  for (const key of ['1', '2', '3']) expect(await press(key)).toBe(true);
  expect(composer.current!.value).toBe('');
  expect(buttons().every((button) => !button.disabled)).toBe(true);
  await act(async () => composer.current!.blur());
  expect(container.querySelectorAll('kbd')).toHaveLength(3);
});

it('leaves digits alone in another field, with a modifier, or in the other pane', async () => {
  await act(async () => root.render(<Chat />));
  expect(await press('1', { metaKey: true })).toBe(true);
  expect(await press('4')).toBe(true);
  await act(async () => container.querySelector<HTMLInputElement>('input')!.focus());
  expect(await press('1')).toBe(true);
  expect(composer.current!.value).toBe('');
  await act(async () => (document.activeElement as HTMLElement).blur());
  await act(async () => root.render(<Chat focused={false} />));
  expect(await press('1')).toBe(true);
  expect(composer.current!.value).toBe('');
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

it('offers nothing to press while the composer takes no input', async () => {
  await act(async () => root.render(<Chat locked />));
  expect(buttons().every((button) => button.disabled)).toBe(true);
  expect(await press('1')).toBe(true);
  expect(composer.current!.value).toBe('');
});
