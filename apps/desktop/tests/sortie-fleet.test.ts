// @vitest-environment jsdom
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { Item, Thread } from '../src/types';

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => undefined) }));

/** A linked host's thread, as the app keeps it beside this host's rows. */
const peer = (id: string, patch: Partial<Thread>) =>
  ({
    id,
    title: id,
    host: 'another-host',
    position: 1,
    placement: 'active',
    status: 'idle',
    unread: false,
    ...patch,
  }) as Thread;

beforeEach(() => {
  vi.resetModules();
  // Only a window with a host behind it has a fleet.
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
});
afterEach(async () => {
  const { stopFleet } = await import('../src/sortie/fleet');
  stopFleet();
  const { peerThreadsStore } = await import('../src/rows');
  peerThreadsStore.set([]);
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
});

test("a linked host's threads are in the fleet, by their state", async () => {
  const { peerThreadsStore } = await import('../src/rows');
  const { fleetNow, startFleet } = await import('../src/sortie/fleet');
  peerThreadsStore.set([peer('remote-run', { status: 'running' }), peer('remote-idle', {})]);
  startFleet();
  const agents = fleetNow().flatMap((warp) => warp.agents);
  expect(agents.map(({ id, state }) => [id, state])).toEqual([
    ['remote-idle', 'idle'],
    ['remote-run', 'run'],
  ]);
});

test("a linked host's thread that waits, finishes or fails is news, and one found is not", async () => {
  const { peerThreadsStore } = await import('../src/rows');
  const { onFleetNews, startFleet } = await import('../src/sortie/fleet');
  peerThreadsStore.set([peer('a', { status: 'running' }), peer('b', { status: 'running' })]);
  startFleet();
  const news: [string, string][] = [];
  onFleetNews((what, id) => news.push([what, id]));

  // A thread seen for the first time is the fleet as found.
  peerThreadsStore.set([
    peer('a', { status: 'running' }),
    peer('b', { status: 'running' }),
    peer('c', { status: 'waiting' }),
  ]);
  expect(news).toEqual([]);

  peerThreadsStore.set([
    peer('a', { status: 'waiting' }),
    peer('b', { status: 'idle', unread: true }),
    peer('c', { status: 'failed' }),
  ]);
  expect(news).toEqual([
    ['hold', 'a'],
    ['done', 'b'],
    ['fault', 'c'],
  ]);

  peerThreadsStore.set([
    peer('a', { status: 'running' }),
    peer('b', { status: 'idle', unread: true }),
    peer('c', { status: 'failed' }),
  ]);
  expect(news.at(-1)).toEqual(['launch', 'a']);
});

test("a thread answers the user only while the last message put to it was the user's own", async () => {
  const { askedByUser, noteAsks } = await import('../src/sortie/fleet');
  const said = (threadId: string, patch: Partial<Item>) =>
    ({ id: 'm', threadId, kind: 'user', text: '', state: 'complete', ...patch }) as Item;
  // A thread no message was seen put to is not known to answer the user.
  expect(askedByUser('a')).toBe(false);
  noteAsks([said('a', {})]);
  expect(askedByUser('a')).toBe(true);
  // What it writes itself changes nothing; an agent's report does.
  noteAsks([said('a', { kind: 'assistant' }), said('a', { kind: 'tool' })]);
  expect(askedByUser('a')).toBe(true);
  noteAsks([said('a', { kind: 'peer' })]);
  expect(askedByUser('a')).toBe(false);
  // A message passed on from another thread, and the scheduler's tick, are not the user's.
  noteAsks([said('b', { from: 'another-thread' }), said('c', { scheduled: true })]);
  expect(askedByUser('b')).toBe(false);
  expect(askedByUser('c')).toBe(false);
});

test('a reply sounds only where it answers the user, and once', async () => {
  const play = vi.fn();
  vi.doMock('../src/sortie/sound', () => ({
    sortieSound: { play, unlock: vi.fn(), stop: vi.fn() },
  }));
  const { peerThreadsStore } = await import('../src/rows');
  const { noteAsks, startFleet } = await import('../src/sortie/fleet');
  const { startCues, stopCues } = await import('../src/sortie/cues');
  document.body.innerHTML =
    '<div class="sidebar"><div class="thread-row selected" data-thread="a"></div></div>';
  peerThreadsStore.set([peer('a', { status: 'running' })]);
  startFleet();
  startCues();
  const turn = () => {
    peerThreadsStore.set([peer('a', { status: 'idle', unread: true })]);
    peerThreadsStore.set([peer('a', { status: 'running' })]);
  };

  // The open thread finishes work an agent's report set it to: no sound.
  noteAsks([{ id: 'r', threadId: 'a', kind: 'peer', text: '', state: 'complete' } as Item]);
  turn();
  expect(play).not.toHaveBeenCalled();

  // It finishes what the user asked: the sound, and not again for what it does next unasked.
  noteAsks([{ id: 'u', threadId: 'a', kind: 'user', text: '', state: 'complete' } as Item]);
  vi.spyOn(performance, 'now').mockReturnValue(1e7);
  turn();
  expect(play.mock.calls).toEqual([['done']]);
  vi.spyOn(performance, 'now').mockReturnValue(2e7);
  turn();
  expect(play.mock.calls).toEqual([['done']]);

  stopCues();
  vi.doUnmock('../src/sortie/sound');
  document.body.innerHTML = '';
});

test("a thread's state is read by its id, a linked host's too, for a pane the list has no row for", async () => {
  const { peerThreadsStore } = await import('../src/rows');
  const { stateOfThread } = await import('../src/sortie/fleet');
  peerThreadsStore.set([
    peer('working', { status: 'running' }),
    peer('waiting', { status: 'waiting' }),
  ]);
  expect(stateOfThread('working')).toBe('run');
  expect(stateOfThread('waiting')).toBe('hold');
  expect(stateOfThread('unknown')).toBeUndefined();
});
