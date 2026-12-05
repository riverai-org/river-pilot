// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { copyText } from '../src/clipboard';
import { MessageMeta } from '../src/MessageMeta';
import { Toast } from '../src/Toast';
import type { Item } from '../src/types';

vi.mock('../src/clipboard', () => ({ copyText: vi.fn().mockResolvedValue(undefined) }));

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();
const item: Item = {
  id: 'message',
  threadId: 'thread',
  kind: 'assistant',
  state: 'complete',
  text: 'The answer is 42.',
};

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.useFakeTimers();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => vi.runOnlyPendingTimers());
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function clickCopy() {
  await act(async () =>
    root.render(
      <>
        <MessageMeta item={item} fail={fail} />
        <Toast />
      </>,
    ),
  );
  await act(async () => container.querySelector<HTMLButtonElement>('.copy-message')!.click());
}

it('confirms a copied message with a toast', async () => {
  await clickCopy();
  expect(copyText).toHaveBeenCalledExactlyOnceWith(item.text);
  expect(document.querySelector('[role="status"]')?.textContent).toBe('Copied');
  expect(fail).not.toHaveBeenCalled();
});

it('sends a failed copy to fail without a toast', async () => {
  const error = new Error('clipboard denied');
  vi.mocked(copyText).mockRejectedValueOnce(error);
  await clickCopy();
  expect(fail).toHaveBeenCalledExactlyOnceWith(error);
  expect(document.querySelector('[role="status"]')).toBeNull();
});
