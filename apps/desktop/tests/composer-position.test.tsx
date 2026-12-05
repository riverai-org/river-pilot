// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { useComposerPosition } from '../src/composerDrafts';

function Composer({ id, text, focus = true }: { id: string; text: string; focus?: boolean }) {
  const ref = useComposerPosition(id, focus);
  return <textarea ref={ref} defaultValue={text} />;
}

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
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
async function render(id: string, text: string, focus = true) {
  await act(async () => root.render(<Composer key={id} id={id} text={text} focus={focus} />));
  return container.querySelector('textarea')!;
}

it('restores each thread’s scroll offsets and selection, including backward ranges', async () => {
  const first = crypto.randomUUID();
  const second = crypto.randomUUID();
  let input = await render(first, 'first long draft');
  input.setSelectionRange(input.value.length, input.value.length);
  input.scrollTop = 300;
  input.scrollLeft = 12;
  input = await render(second, 'second long draft');
  input.setSelectionRange(2, 8, 'backward');
  input.scrollTop = 100;
  input = await render(first, 'first long draft');
  expect(document.activeElement).toBe(input);
  expect(input.selectionStart).toBe(input.value.length);
  expect(input.selectionEnd).toBe(input.value.length);
  expect(input.scrollTop).toBe(300);
  expect(input.scrollLeft).toBe(12);
  input = await render(second, 'second long draft');
  expect(input.selectionStart).toBe(2);
  expect(input.selectionEnd).toBe(8);
  expect(input.selectionDirection).toBe('backward');
  expect(input.scrollTop).toBe(100);
});

it('captures the latest DOM value and position rather than the mounted draft', async () => {
  const id = crypto.randomUUID();
  let input = await render(id, 'initial');
  input.value = 'newer draft';
  input.setSelectionRange(3, 3);
  input.scrollTop = 90;
  await render(crypto.randomUUID(), 'other');
  input = await render(id, 'newer draft');
  expect(input.selectionStart).toBe(3);
  expect(input.scrollTop).toBe(90);
});

it('does not restore stale positions when the draft changed while unmounted', async () => {
  const id = crypto.randomUUID();
  let input = await render(id, 'old draft');
  input.setSelectionRange(1, 4);
  input.scrollTop = 100;
  await render(crypto.randomUUID(), 'other');
  input = await render(id, 'replacement draft');
  expect(input.selectionStart).toBe(input.value.length);
  expect(input.selectionEnd).toBe(input.value.length);
  expect(input.scrollTop).toBe(0);
});

it('does not steal focus from pending questions and retains position when focus returns', async () => {
  const id = crypto.randomUUID();
  const input = await render(id, 'question draft', false);
  expect(document.activeElement).not.toBe(input);
  input.setSelectionRange(2, 6, 'forward');
  input.scrollTop = 70;
  await render(id, 'question draft', true);
  expect(document.activeElement).toBe(input);
  expect(input.selectionStart).toBe(2);
  expect(input.selectionEnd).toBe(6);
  expect(input.scrollTop).toBe(70);
});
