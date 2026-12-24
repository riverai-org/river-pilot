// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { DaemonCapabilities } from '../src/hooks';
import { MoveUnderMenu, parentChoices } from '../src/MoveUnderMenu';
import type { Thread } from '../src/types';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));

function thread(id: string, patch: Partial<Thread> = {}): Thread {
  return {
    id,
    title: id,
    cwd: `/work/${id}`,
    model: '',
    effort: '',
    placement: 'active',
    hold: '',
    status: 'idle',
    unread: false,
    warp: 'warp',
    ...patch,
  } as Thread;
}

it('lists only the threads the host could put a thread under, by title', () => {
  const worker = thread('worker');
  const threads = [
    worker,
    thread('reviewer', { title: 'Review' }),
    thread('captain', { title: 'Captain' }),
    thread('child', { parent: 'worker' }),
    thread('grandchild', { parent: 'child' }),
    thread('elsewhere', { warp: 'other' }),
    thread('later', { placement: 'backlog' }),
    thread('conversation', {
      published: { agent: 'a', conversation: 'c', caller: { login: 'teammate' } },
    }),
    thread('remote', { host: 'linked-host' }),
    thread('under-remote', { parent: 'remote' }),
    thread('unconfirmed', { provisional: {} }),
    thread('gone', { deleted: true }),
  ];
  expect(parentChoices(worker, threads).map((each) => each.id)).toEqual(['captain', 'reviewer']);
  // Only a thread with no parent, in a warp, that does not act for the user.
  for (const subject of [
    thread('child', { parent: 'captain' }),
    thread('loose', { warp: null }),
    thread('chief', { delegate: true }),
    thread('old', { placement: 'retired' }),
  ])
    expect(parentChoices(subject, [...threads, subject])).toEqual([]);
});

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function render(move: (parent: string) => Promise<unknown>, capabilities: string[]) {
  await act(async () =>
    root.render(
      <DaemonCapabilities.Provider value={capabilities}>
        <MoveUnderMenu
          thread={thread('worker')}
          threads={[thread('worker'), thread('captain', { title: 'Captain' })]}
          move={move}
        />
      </DaemonCapabilities.Provider>,
    ),
  );
}

it('moves the thread under the thread chosen, and shows the reason the host refuses one', async () => {
  const move = vi
    .fn<(parent: string) => Promise<unknown>>()
    .mockRejectedValueOnce(
      new Error(
        'Captain is shared with teammates; stop sharing it before moving a thread under it',
      ),
    )
    .mockResolvedValueOnce(undefined);
  await render(move, ['set_parent']);
  const opener = container.querySelector<HTMLButtonElement>('[aria-haspopup="menu"]')!;
  expect(opener.textContent).toContain('Move under…');
  await act(async () => opener.click());
  const choice = () =>
    [...container.querySelectorAll<HTMLButtonElement>('[aria-label="Move under"] button')].find(
      (button) => button.textContent === 'Captain',
    )!;
  await act(async () => choice().click());
  expect(move).toHaveBeenCalledWith('captain');
  expect(container.querySelector('[role="alert"]')?.textContent).toBe(
    'Captain is shared with teammates; stop sharing it before moving a thread under it',
  );
  await act(async () => choice().click());
  expect(move).toHaveBeenCalledTimes(2);
  expect(container.querySelector('[role="alert"]')).toBeNull();
});

it('offers nothing when the thread runs on a River Pilot that cannot move it', async () => {
  await render(vi.fn(), ['delete_thread']);
  expect(container.textContent).toBe('');
});
