// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { DeliveryMark, readMessages } from '../src/DeliveryMark';
import type { Item } from '../src/types';

const item = (id: string, kind: Item['kind']): Item => ({
  id,
  kind,
  threadId: 'thread',
  state: 'complete',
  text: '',
});

test('a message is read once the agent thinks, calls a tool or replies after it', () => {
  expect(readMessages([item('ask', 'user')])).toEqual(new Set());
  expect(readMessages([item('ask', 'user'), item('think', 'reasoning')])).toEqual(new Set(['ask']));
  expect(
    readMessages([
      item('first', 'user'),
      item('run', 'tool'),
      item('second', 'user'),
      item('reply', 'assistant'),
      item('third', 'user'),
    ]),
  ).toEqual(new Set(['first', 'second']));
  // A notice from the host is not the agent at work.
  expect(readMessages([item('ask', 'user'), item('note', 'system')])).toEqual(new Set());
});

let container: HTMLElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  container = document.body.appendChild(document.createElement('div'));
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

test('received is one check and read is two', async () => {
  const strokes = async (receipt: 'received' | 'read') => {
    await act(async () => root.render(<DeliveryMark receipt={receipt} />));
    const mark = container.querySelector('.delivery-mark')!;
    return { label: mark.getAttribute('aria-label'), paths: mark.querySelectorAll('path').length };
  };
  expect(await strokes('received')).toEqual({ label: 'Received by the host', paths: 1 });
  expect(await strokes('read')).toEqual({ label: 'Read by the agent', paths: 2 });
});
