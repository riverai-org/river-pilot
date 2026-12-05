// @vitest-environment jsdom
import { act, useEffect } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { setFlagsFromString } from 'node:v8';
import { runInNewContext } from 'node:vm';
import { afterEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { useAfterConfirmed } from '../src/afterConfirmed';
import { confirm, confirmedAction, confirmedLatest, hold, waitCount } from '../src/provisional';
import type { Thread } from '../src/types';
import { WarpDialog } from '../src/WarpDialog';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => ({})) }));
Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

/** The garbage collector, exposed for this test even when Node was started without `--expose-gc`. */
const collect: () => void =
  globalThis.gc ??
  (() => {
    setFlagsFromString('--expose-gc');
    return runInNewContext('gc') as () => void;
  })();

async function collectGarbage() {
  for (let pass = 0; pass < 5; pass++) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    collect();
  }
}

let held: string | undefined;
afterEach(async () => {
  if (held) await act(async () => confirm(held!));
  held = undefined;
  vi.mocked(invoke).mockClear();
});

/** A thread whose create never answers, as when its reply was lost. */
function lostCreate() {
  held = crypto.randomUUID();
  hold(held);
  return held;
}

it('settles a dismissed confirmation waiter without an answer to the lost create', async () => {
  const id = lostCreate();
  const action = vi.fn(async () => {});
  const settled = vi.fn();
  function Waiting() {
    const { run } = useAfterConfirmed();
    useEffect(() => {
      void run([id], action).then(settled);
    }, [run]);
    return null;
  }
  const root = createRoot(document.createElement('div'));
  await act(async () => root.render(<Waiting />));
  expect(settled).not.toHaveBeenCalled();
  expect(waitCount()).toBe(1);
  await act(async () => root.unmount());
  expect(action).not.toHaveBeenCalled();
  expect(settled).toHaveBeenCalledWith(false);
  expect(waitCount()).toBe(0);
});

it('releases a dismissed action and what it captured, not under the lost create', async () => {
  const id = lostCreate();
  let weak!: WeakRef<object>;
  function Waiting() {
    const { run } = useAfterConfirmed();
    useEffect(() => {
      const draft = { bytes: new Uint8Array(4 << 20), marker: id };
      weak = new WeakRef(draft);
      void run([id], async () => {
        if (draft.marker !== id) throw new Error('wrong action');
      });
    }, [run]);
    return null;
  }
  const root = createRoot(document.createElement('div'));
  await act(async () => root.render(<Waiting />));
  await act(async () => root.unmount());
  await collectGarbage();
  // The create is still unanswered, and the dismissed action is gone.
  expect(weak.deref()).toBeUndefined();
});

it('keeps no wait or dialog after a warp dialog is opened and cancelled 10 times on a lost create', async () => {
  const id = lostCreate();
  const thread = { id, title: 'New thread' } as Thread;
  // jsdom has no modal dialogs. Plain functions, not mocks: a mock would keep
  // every dialog it was called on, and what the dialog held.
  HTMLDialogElement.prototype.showModal = function () {};
  HTMLDialogElement.prototype.close = function () {};
  const targets: WeakRef<object>[] = [];
  const container = document.createElement('div');
  document.body.append(container);
  const root: Root = createRoot(container);
  /**
   * Opens the dialog, asks for a warp, and cancels while it waits. Its own
   * function, so the test's suspended frame keeps no cycle's state.
   */
  async function cycle(index: number) {
    // A new object each time, as each opening of the dialog has its own state.
    const target = { thread: { ...thread } };
    targets.push(new WeakRef(target));
    await act(async () =>
      root.render(<WarpDialog target={target} warps={[]} close={() => root.render(null)} />),
    );
    const name = container.querySelector<HTMLInputElement>('.warp-dialog input[required]')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
        name,
        `Warp ${index}`,
      );
      name.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () =>
      container.querySelector<HTMLFormElement>('.warp-dialog form')!.requestSubmit(),
    );
    // It waits for the thread's host, and can still be cancelled.
    expect(container.querySelector('.warp-dialog button[type="submit"]')?.textContent).toBe(
      'Waiting for the new thread…',
    );
    expect(waitCount()).toBe(1);
    const cancel = container.querySelector<HTMLButtonElement>(
      '.warp-dialog button[type="button"]',
    )!;
    expect(cancel.disabled).toBe(false);
    await act(async () => cancel.click());
    expect(container.querySelector('.warp-dialog')).toBeNull();
    expect(waitCount()).toBe(0);
  }
  // A dialog that kept its wait would show in the first cycle (its wait
  // still counted, its target still reachable); ten show none piles up.
  for (let index = 0; index < 10; index++) await cycle(index);
  // React's root keeps the last element it rendered, a dialog that waited
  // for nothing included, until it unmounts.
  await act(async () => root.unmount());
  container.remove();
  await collectGarbage();
  // The create is still unanswered, and no dialog, or what it asked, is kept.
  expect(waitCount()).toBe(0);
  expect(targets.filter((target) => target.deref() !== undefined)).toHaveLength(0);
  // The host has the thread at last: none of the cancelled warps is created.
  await act(async () => confirm(id));
  held = undefined;
  expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === 'act')).toEqual([]);
});

it('drops a warp move’s wait the moment its drag ends', async () => {
  const id = lostCreate();
  const ended = new AbortController();
  let weak!: WeakRef<object>;
  (() => {
    const captured = { bytes: new Uint8Array(4 << 20) };
    weak = new WeakRef(captured);
    void confirmedAction(
      { action: 'move_warp', warp: 'w', placement: 'active', before: id },
      ended.signal,
    ).then(
      () => captured,
      () => undefined,
    );
  })();
  expect(waitCount()).toBe(1);
  ended.abort();
  expect(waitCount()).toBe(0);
  await collectGarbage();
  expect(weak.deref()).toBeUndefined();
});

it('keeps one wait, the last, for a one-shot action asked again and again', async () => {
  const id = lostCreate();
  const copies = Array.from({ length: 100 }, () =>
    confirmedLatest('copy', [id], new AbortController().signal).then(
      () => 'copied',
      (error: unknown) => (error as Error).name,
    ),
  );
  expect(waitCount()).toBe(1);
  await act(async () => confirm(id));
  held = undefined;
  const outcomes = await Promise.all(copies);
  expect(outcomes.slice(0, 99).every((outcome) => outcome === 'Cancelled')).toBe(true);
  expect(outcomes[99]).toBe('copied');
  expect(waitCount()).toBe(0);
});
