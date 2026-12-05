// @vitest-environment jsdom
import { act } from 'react';
import { readFileSync } from 'node:fs';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { LINK_PREFIX } from '../src/linkError';
import { ThreadHeader } from '../src/ThreadHeader';
import type { Thread } from '../src/types';

const mocks = vi.hoisted(() => ({
  workflow: vi.fn(),
  events: new Map<string, (event: { payload: unknown }) => void>(),
}));
vi.mock('../src/api', () => ({ workflow: mocks.workflow }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (name: string, listener: (event: { payload: unknown }) => void) => {
    mocks.events.set(name, listener);
    return () => mocks.events.delete(name);
  },
}));

const raw = `${LINK_PREFIX}f80eac92 is not linked to this daemon; add it in Settings → Hosts`;

afterEach(() => {
  mocks.events.clear();
  mocks.workflow.mockReset();
  document.body.innerHTML = '';
});

it('shows a workspace refresh the link failed as offline, and clears it once the host syncs', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  mocks.workflow.mockRejectedValueOnce(raw).mockResolvedValue({});
  const container = document.createElement('div');
  document.body.append(container);
  const thread = { id: 'thread', title: 'Peer', cwd: '/w', host: 'f80eac92' } as Thread;
  await act(async () =>
    createRoot(container).render(<ThreadHeader thread={thread} detailsError="" />),
  );
  expect(container.textContent).toContain('offline; retrying');
  expect(container.textContent).not.toContain(LINK_PREFIX.trim());
  expect(container.querySelector('details')).toBeNull();
  await act(async () => mocks.events.get('river-pilot-peer-synced')?.({ payload: { host: 'f80eac92' } }));
  expect(container.textContent).not.toContain('offline; retrying');
});

it("keeps the header's layout as the owner goes offline and back", async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  mocks.workflow.mockResolvedValue({});
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  const peer = { id: 'thread', title: 'Peer', cwd: '/w', host: 'f80eac92' } as Thread;
  const thread = { ...peer, hold: 'release freeze' };
  const show = (ownerOffline: boolean) =>
    act(async () =>
      root.render(
        <ThreadHeader
          thread={thread}
          details={{ prs: [], ownerOffline } as never}
          detailsError=""
        />,
      ),
    );
  const main = () => container.querySelector('.header-main')!;
  const layout = () =>
    [...main().children]
      .filter((child) => getComputedStyle(child).position !== 'absolute')
      .map((child) => [child, child.textContent]);
  await show(false);
  const before = layout();
  expect(before.map(([, text]) => text)).toEqual(['Hold: release freeze']);
  const status = main().querySelector('[role="status"]')!;
  expect(status.textContent).toBe('');

  await show(true);
  expect(layout()).toEqual(before);
  expect(main().querySelector('[role="status"]')).toBe(status);
  expect(status.textContent).toContain('offline; retrying');
  const { position, width, height } = getComputedStyle(status);
  expect([position, width, height]).toEqual(['absolute', '1px', '1px']);
  expect([...container.children].map((child) => child.className)).toEqual(['thread-header']);

  await show(false);
  expect(layout()).toEqual(before);
  expect(status.textContent).toBe('');
  style.remove();
});

it('asks nothing about a thread its host has not confirmed, and reads its workspace once it does', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  mocks.workflow.mockResolvedValue({});
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  const thread = { id: 'new', title: 'New thread', cwd: '/w' } as Thread;
  await act(async () =>
    root.render(<ThreadHeader thread={{ ...thread, provisional: {} }} detailsError="" />),
  );
  expect(mocks.workflow).not.toHaveBeenCalled();
  await act(async () => root.render(<ThreadHeader thread={thread} detailsError="" />));
  expect(mocks.workflow).toHaveBeenCalledWith('new', 'workspace');
});
