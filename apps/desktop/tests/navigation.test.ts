import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  createNavigation,
  NAVIGATION_KEY,
  NAVIGATION_LIMIT,
  savedThreadLocation,
  type Location,
} from '../src/navigation';
import { destinationName } from '../src/destinations';
import { closeTab, savedWorkspace } from '../src/workspace';

function setup(initial: Location = { thread: 'a' }) {
  const values = new Map<string, string>();
  const storage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => {
      values.set(key, value);
    },
  };
  const capture = vi.fn(() => ({
    status: { id: 'event', offset: -8, top: 320, height: 480, needsTop: 20 },
  }));
  return { storage, capture, history: createNavigation(initial, storage, capture) };
}

describe('thread workspace navigation', () => {
  afterEach(() => vi.unstubAllGlobals());

  it.each(['needs', 'daily'] as const)(
    'never carries %s into a thread without it selected',
    (kind) => {
      const { storage } = setup();
      vi.stubGlobal('localStorage', storage);
      const document = { id: kind, kind };
      expect(savedThreadLocation('b')).toEqual({ thread: 'b', document: undefined });
      storage.setItem('river-pilot-workspace-b', JSON.stringify({ active: '', tabs: [document] }));
      expect(savedThreadLocation('b')).toEqual({ thread: 'b', document: undefined });
      const scratchpad = { id: 'scratchpad', kind: 'scratchpad' };
      storage.setItem(
        'river-pilot-workspace-b',
        JSON.stringify({ active: scratchpad.id, tabs: [document, scratchpad] }),
      );
      expect(savedThreadLocation('b')).toEqual({ thread: 'b', document: scratchpad });
      storage.setItem('river-pilot-workspace-b', JSON.stringify({ active: kind, tabs: [document] }));
      expect(savedThreadLocation('b')).toEqual({ thread: 'b', document });
    },
  );
});

describe('the retired PRs view', () => {
  it('drops a saved PRs tab, so closing its neighbour never lands on it', () => {
    const plans = { id: 'plans', kind: 'plans' };
    const workspace = savedWorkspace(
      JSON.stringify({ tabs: [{ id: 'prs', kind: 'prs' }, plans], active: 'prs', document: '' }),
    );
    expect(workspace).toEqual({ tabs: [plans], active: '', document: '' });
    expect(closeTab({ ...workspace, active: 'plans' }, 'plans')).toEqual({
      tabs: [],
      active: '',
      document: '',
    });
  });

  it('opens no PRs tab for a thread whose saved workspace had it open', () => {
    const { storage } = setup();
    vi.stubGlobal('localStorage', storage);
    storage.setItem(
      'river-pilot-workspace-b',
      JSON.stringify({ active: 'prs', tabs: [{ id: 'prs', kind: 'prs' }] }),
    );
    expect(savedThreadLocation('b')).toEqual({ thread: 'b', document: undefined });
    vi.unstubAllGlobals();
  });

  it("opens a saved PRs entry as the sidebar's Pull requests page", () => {
    const values = new Map([
      [
        NAVIGATION_KEY,
        JSON.stringify({
          back: [{ location: { thread: 'a', document: { id: 'prs', kind: 'prs' } } }],
          current: { location: { thread: 'a', document: { id: 'prs', kind: 'prs' } } },
          forward: [],
        }),
      ],
    ]);
    const storage = {
      getItem: (key: string) => values.get(key) ?? null,
      setItem: (key: string, value: string) => void values.set(key, value),
    };
    const history = createNavigation({ thread: 'a' }, storage);
    expect(history.getState().current.location).toEqual({ thread: 'a', destination: 'prs' });
    expect(history.getState().back[0].location).toEqual({ thread: 'a', destination: 'prs' });
  });
});

describe('a page since removed', () => {
  it('restores a place saved on the Overview page as its conversation', () => {
    const values = new Map([
      [
        NAVIGATION_KEY,
        JSON.stringify({
          back: [
            { location: { thread: 'a', destination: 'overview' } },
            { location: { thread: 'a', destination: 'inbox' } },
          ],
          current: { location: { thread: 'a', destination: 'overview' } },
          forward: [
            { location: { thread: 'b', destination: 'prs' } },
            { location: { destination: 'overview' } },
          ],
        }),
      ],
    ]);
    const storage = {
      getItem: (key: string) => values.get(key) ?? null,
      setItem: (key: string, value: string) => void values.set(key, value),
    };
    const history = createNavigation({ thread: 'a' }, storage);
    const state = history.getState();
    expect(state.current.location).toEqual({ thread: 'a' });
    expect(state.back.map((entry) => entry.location)).toEqual([
      { thread: 'a' },
      { thread: 'a', destination: 'inbox' },
    ]);
    expect(state.forward.map((entry) => entry.location)).toEqual([
      { thread: 'b', destination: 'prs' },
      {},
    ]);
    // Back and Forward name every place without a throw.
    for (const name of ['overview', 'nowhere']) expect(destinationName(name)).toBeUndefined();
    expect(destinationName('prs')).toBe('Pull requests');
    history.go('back');
    expect(history.getState().current.location).toEqual({ thread: 'a', destination: 'inbox' });
  });
});

describe('navigation history', () => {
  it('carries the status-board scroll checkpoint through question navigation and history', () => {
    const document = { id: 'needs', kind: 'needs' } as const;
    const { history, capture, storage } = setup({ thread: 'a', document });
    const destination = { thread: 'b', document, item: 'question', need: 'need' };
    history.navigate(destination);
    expect(history.getState().current.location).toEqual(destination);
    expect(history.getState().current.view).toEqual(capture());
    history.go('back');
    expect(history.getState().current.location.thread).toBe('a');
    expect(history.getState().current.view).toEqual(capture());
    history.go('forward');
    expect(history.getState().current.location).toEqual(destination);
    expect(createNavigation({}, storage).getState()).toEqual(history.getState());
  });

  it('pushes and traverses both directions without recording replay as navigation', () => {
    const { history } = setup();
    history.navigate({ thread: 'b', item: 'answer' });
    history.navigate({ thread: 'c' });
    expect(history.getState().back.map((entry) => entry.location.thread)).toEqual(['a', 'b']);
    history.go('back');
    expect(history.getState().current.location).toEqual({ thread: 'b', item: 'answer' });
    history.go('back');
    history.go('back');
    expect(history.getState().current.location.thread).toBe('a');
    history.go('forward');
    history.go('forward');
    const end = history.getState();
    history.go('forward');
    expect(history.getState()).toBe(end);
  });

  it("keeps a browser tab's address in the entry that shows it, so history back reopens its page", () => {
    const { history, storage } = setup();
    const blank = { id: 'web-1', kind: 'browser' as const, url: '' };
    history.navigate({ thread: 'a', document: blank });
    // The same place, so navigating to it again changes nothing; amending brings it up to date.
    const loaded = { ...blank, url: 'https://example.com/', title: 'Example' };
    history.navigate({ thread: 'a', document: loaded }, { replace: true });
    expect(history.getState().current.location.document).toEqual(blank);
    const entry = history.getState().current;
    history.amend({ thread: 'a', document: loaded });
    expect(history.getState().current.location.document).toEqual(loaded);
    // The entry is the same one, so what waits on this place being current still finds it.
    expect(history.getState().current).toBe(entry);
    expect(history.getState().back).toHaveLength(1);
    // Another place is not this entry's to describe.
    history.amend({ thread: 'b' });
    expect(history.getState().current.location.thread).toBe('a');
    history.navigate({ thread: 'a' });
    history.go('back');
    expect(history.getState().current.location.document).toEqual(loaded);
    expect(createNavigation({}, storage).getState().current.location.document).toEqual(loaded);
  });

  it('drops the forward branch only on a new push', () => {
    const { history } = setup();
    history.navigate({ thread: 'b' });
    history.navigate({ thread: 'c' });
    history.go('back');
    history.navigate({ thread: 'd' });
    expect(history.getState().forward).toEqual([]);
    expect(history.getState().back.map((entry) => entry.location.thread)).toEqual(['a', 'b']);
  });

  it('replaces automatic focus without polluting either stack', () => {
    const { history } = setup();
    history.navigate({ thread: 'b' });
    history.navigate({ thread: 'c' });
    history.go('back');
    history.navigate({ thread: 'spawned' }, { replace: true });
    expect(history.getState().back.map((entry) => entry.location.thread)).toEqual(['a']);
    expect(history.getState().forward.map((entry) => entry.location.thread)).toEqual(['c']);
    history.go('forward');
    history.go('back');
    expect(history.getState().current.location.thread).toBe('spawned');
  });

  it('deduplicates semantic destinations, not object ordering or request nonces', () => {
    const { history, capture } = setup({
      thread: 'a',
      document: {
        id: 'file:/a',
        kind: 'file',
        host: null,
        path: '/a',
        cwd: '/',
        location: { line: 3, column: 4, request: 1 },
      },
    });
    const before = history.getState();
    const listener = vi.fn();
    history.subscribe(listener);
    history.navigate({
      document: {
        cwd: '/',
        host: null,
        path: '/a',
        kind: 'file',
        id: 'file:/a',
        location: { column: 4, line: 3, request: 2 },
      },
      thread: 'a',
      destination: undefined,
    });
    expect(history.getState()).toBe(before);
    expect(listener).not.toHaveBeenCalled();
    expect(capture).not.toHaveBeenCalled();
    history.navigate({ ...before.current.location, item: 'item' });
    expect(history.getState().back).toHaveLength(1);
  });

  it('distinguishes documents, warp filters, needs and file line targets', () => {
    const { history } = setup();
    const destinations: Location[] = [
      { thread: 'a', document: { id: 'needs', kind: 'needs' } },
      { thread: 'a', warpFilter: 'warp' },
      { thread: 'a', need: 'question' },
      {
        thread: 'a',
        document: {
          id: 'file:/a',
          kind: 'file',
          host: null,
          path: '/a',
          cwd: '/',
          location: { line: 2, column: 1, request: 1 },
        },
      },
      {
        thread: 'a',
        document: {
          id: 'file:/a',
          kind: 'file',
          host: null,
          path: '/a',
          cwd: '/',
          location: { line: 3, column: 1, request: 1 },
        },
      },
    ];
    for (const destination of destinations) history.navigate(destination);
    expect(history.getState().back).toHaveLength(destinations.length);
  });

  it('caps the total retained history at 200 entries', () => {
    const { history } = setup();
    for (let index = 0; index < 250; index++) history.navigate({ thread: String(index) });
    expect(history.getState().back).toHaveLength(NAVIGATION_LIMIT - 1);
    for (let index = 0; index < 210; index++) history.go('back');
    expect(history.getState().current.location.thread).toBe('50');
    expect(history.getState().forward).toHaveLength(NAVIGATION_LIMIT - 1);
  });

  it('persists both stacks, destination titles and scroll checkpoints per storage session', () => {
    const { history, storage, capture } = setup();
    history.navigate({ thread: 'b' }, { title: 'Destination' });
    expect(history.getState().back[0].view).toEqual(capture());
    history.go('back');
    history.save();
    const reloaded = createNavigation({}, storage);
    expect(reloaded.getState()).toEqual(history.getState());
    reloaded.go('forward');
    expect(reloaded.getState().current.title).toBe('Destination');
    expect(storage.getItem(NAVIGATION_KEY)).not.toBeNull();
    expect(setup().history.getState().back).toEqual([]);
  });

  it('does not replay the current file position on reload but preserves both history stacks', () => {
    const file = (line: number): Location => ({
      thread: 'a',
      document: {
        id: 'file:/repo/notes.md',
        kind: 'file',
        host: null,
        path: '/repo/notes.md',
        cwd: '/repo',
        location: { line, column: 2, request: line },
      },
    });
    const { history, storage } = setup(file(3));
    history.navigate(file(16), { title: 'Notes' });
    history.navigate(file(30));
    history.go('back');
    history.save();
    const before = history.getState();
    const reloaded = createNavigation({}, storage);
    expect(reloaded.getState()).toEqual({
      ...before,
      current: {
        ...before.current,
        location: {
          thread: 'a',
          document: {
            id: 'file:/repo/notes.md',
            kind: 'file',
            host: null,
            path: '/repo/notes.md',
            cwd: '/repo',
          },
        },
      },
    });
    expect(history.getState().current.location).toEqual(file(16));
    reloaded.go('back');
    expect(reloaded.getState().current.location).toEqual(file(3));
    reloaded.go('forward');
    reloaded.go('forward');
    expect(reloaded.getState().current.location).toEqual(file(30));
  });

  it('retains new file position requests before and after restoring a session', () => {
    const destination: Location = {
      thread: 'a',
      document: {
        id: 'file:/repo/notes.md',
        kind: 'file',
        host: null,
        path: '/repo/notes.md',
        cwd: '/repo',
        location: { line: 16, column: 2, request: 1 },
      },
    };
    const { history, storage } = setup(destination);
    expect(history.getState().current.location).toEqual(destination);
    history.save();
    const reloaded = createNavigation({}, storage);
    reloaded.navigate(destination);
    expect(reloaded.getState().current.location).toEqual(destination);
    expect(reloaded.getState().back).toHaveLength(1);
  });

  it('unsubscribes listeners', () => {
    const { history } = setup();
    const listener = vi.fn();
    const stop = history.subscribe(listener);
    history.navigate({ thread: 'b' });
    stop();
    history.go('back');
    expect(listener).toHaveBeenCalledTimes(1);
  });
});
