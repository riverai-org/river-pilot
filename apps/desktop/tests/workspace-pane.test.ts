import { describe, expect, it, vi } from 'vitest';
import type { Location } from '../src/navigation';
import {
  GLOBAL_WORKSPACE_PANE_KEY,
  SHARED_WORKSPACE_PANE_KEY,
  createWorkspacePaneStore,
  opensDocument,
  paneStart,
  startsOpen,
  workspacePaneKey,
} from '../src/workspacePane';

function memoryStorage(initial: Record<string, string> = {}) {
  const values = new Map(Object.entries(initial));
  return {
    values,
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => void values.set(key, value),
  };
}

describe('workspace pane store', () => {
  it('keeps one choice per thread', () => {
    const storage = memoryStorage();
    const panes = createWorkspacePaneStore(storage);
    panes.set('a', true);
    panes.set('b', false);
    expect(panes.shown('a')).toBe(true);
    expect(panes.shown('b')).toBe(false);

    const restored = createWorkspacePaneStore(storage);
    expect(restored.shown('a')).toBe(true);
    expect(restored.shown('b')).toBe(false);
    expect(storage.values.has(SHARED_WORKSPACE_PANE_KEY)).toBe(false);
  });

  it('keeps the pane of a thread without a choice closed until it has a tab', () => {
    expect(createWorkspacePaneStore(memoryStorage()).shown('a')).toBe(false);
    expect(createWorkspacePaneStore(memoryStorage()).shown('')).toBe(false);
    const tabs = (...kinds: string[]) =>
      JSON.stringify({ tabs: kinds.map((kind) => ({ id: kind, kind })), active: '', document: '' });
    const open = createWorkspacePaneStore(
      memoryStorage({
        'river-pilot-workspace-a': tabs('plans'),
        'river-pilot-workspace-b': tabs(),
        'river-pilot-workspace-c': tabs('work'),
        [workspacePaneKey('c')]: 'hidden',
      }),
    );
    expect(open.shown('a')).toBe(true);
    expect(open.shown('b')).toBe(false);
    expect(open.shown('c')).toBe(false);
  });

  it('starts the sidebar open on a large screen only when a sidebar is chosen in a wide window', () => {
    // A 16-inch MacBook's screen is large and a 14-inch one's is not, at their default scaling.
    expect(startsOpen(1728, true, 'beside')).toBe(true);
    expect(startsOpen(1512, true, 'beside')).toBe(false);
    // Not in a window with no room for the column, and never where the tabs are over the chat.
    expect(startsOpen(1728, false, 'beside')).toBe(false);
    expect(startsOpen(1728, true, 'takeover')).toBe(false);

    const storage = memoryStorage({ [workspacePaneKey('b')]: 'hidden' });
    const panes = createWorkspacePaneStore(storage, () => true);
    expect(panes.shown('a')).toBe(true);
    // A thread's own choice still holds, and the start is no choice: nothing is saved.
    expect(panes.shown('b')).toBe(false);
    expect(storage.values.has(workspacePaneKey('a'))).toBe(false);
  });

  it('persists pane placement in localStorage and honors an unset legacy session choice', () => {
    const local = memoryStorage();
    const session = memoryStorage();
    vi.stubGlobal('localStorage', local);
    vi.stubGlobal('sessionStorage', session);
    try {
      expect(paneStart.get()).toBe('takeover');
      // A legacy in-session choice is honored until localStorage holds a preference.
      session.setItem('river-pilot-pane-placement', 'beside');
      expect(paneStart.get()).toBe('beside');
      paneStart.set('takeover');
      expect(local.getItem('river-pilot-pane-start')).toBe('takeover');
      expect(paneStart.get()).toBe('takeover');
      paneStart.set('beside');
      expect(local.getItem('river-pilot-pane-start')).toBe('beside');
      expect(paneStart.get()).toBe('beside');
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('gives a thread without a choice the setting every thread shared before', () => {
    expect(
      createWorkspacePaneStore(memoryStorage({ [SHARED_WORKSPACE_PANE_KEY]: 'shown' })).shown('a'),
    ).toBe(true);
    const hidden = createWorkspacePaneStore(
      memoryStorage({ [SHARED_WORKSPACE_PANE_KEY]: 'hidden' }),
    );
    expect(hidden.shown('a')).toBe(false);
    expect(hidden.shown('')).toBe(false);
    const chosen = createWorkspacePaneStore(
      memoryStorage({ [SHARED_WORKSPACE_PANE_KEY]: 'hidden', [workspacePaneKey('a')]: 'shown' }),
    );
    expect(chosen.shown('a')).toBe(true);
    expect(chosen.shown('b')).toBe(false);
  });

  it('shows or hides the pane for every thread at once unless each keeps its own', () => {
    const storage = memoryStorage({ [workspacePaneKey('b')]: 'shown' });
    let perThread = false;
    const panes = createWorkspacePaneStore(storage, undefined, () => perThread);
    const listener = vi.fn();
    panes.subscribe(listener);
    // Before any choice for all, each thread falls back to its own.
    expect(panes.shown('a')).toBe(false);
    expect(panes.shown('b')).toBe(true);
    panes.set('a', true);
    expect(storage.values.get(GLOBAL_WORKSPACE_PANE_KEY)).toBe('shown');
    expect([panes.shown('a'), panes.shown('b'), panes.shown('c')]).toEqual([true, true, true]);
    panes.set('b', false);
    expect([panes.shown('a'), panes.shown('b'), panes.shown('c')]).toEqual([false, false, false]);
    expect(listener).toHaveBeenCalledTimes(2);
    panes.set('c', false);
    expect(listener).toHaveBeenCalledTimes(2);
    // Per thread, each thread's own choice holds again, untouched by the choice for all.
    perThread = true;
    expect(panes.shown('b')).toBe(true);
    panes.set('a', true);
    expect([panes.shown('a'), panes.shown('c')]).toEqual([true, false]);
    expect(storage.values.get(GLOBAL_WORKSPACE_PANE_KEY)).toBe('hidden');
  });

  it('tells subscribers only about a change', () => {
    const panes = createWorkspacePaneStore(memoryStorage());
    const listener = vi.fn();
    const stop = panes.subscribe(listener);
    expect(panes.shown('a')).toBe(false);
    panes.set('a', false);
    expect(listener).not.toHaveBeenCalled();
    panes.set('a', true);
    expect(listener).toHaveBeenCalledTimes(1);
    stop();
    panes.set('a', false);
    expect(listener).toHaveBeenCalledTimes(1);
  });

  it('each thread keeps its own choice after a switch', () => {
    const panes = createWorkspacePaneStore(memoryStorage());
    panes.set('a', true);
    expect(panes.shown('b')).toBe(false);
    expect(panes.shown('a')).toBe(true);
  });

  it("shows a thread's pane while another thread is on screen", () => {
    const panes = createWorkspacePaneStore(memoryStorage());
    panes.set('b', true);
    expect(panes.shown('b')).toBe(true);
    expect(panes.shown('a')).toBe(false);
  });

  it('keeps each thread choice independent across switches and restarts', () => {
    const storage = memoryStorage({
      [workspacePaneKey('a')]: 'shown',
      [workspacePaneKey('c')]: 'hidden',
      'river-pilot-workspace-c': JSON.stringify({ tabs: [{ id: 'plans', kind: 'plans' }], active: '' }),
    });
    const panes = createWorkspacePaneStore(storage);
    // Visiting b (no file, no saved choice) shows no pane, and leaves a's open choice intact.
    expect(panes.shown('a')).toBe(true);
    expect(panes.shown('b')).toBe(false);
    expect(panes.shown('a')).toBe(true);
    // Explicitly hiding c keeps c closed even after visiting a.
    expect(panes.shown('c')).toBe(false);
    expect(storage.getItem(workspacePaneKey('a'))).toBe('shown');
    expect(storage.getItem(workspacePaneKey('c'))).toBe('hidden');
    expect(storage.values.has(workspacePaneKey('b'))).toBe(false);

    const restored = createWorkspacePaneStore(storage);
    expect([restored.shown('a'), restored.shown('b'), restored.shown('c')]).toEqual([
      true,
      false,
      false,
    ]);
  });
});

describe('opensDocument', () => {
  const plan = { id: 'plan:p', kind: 'plan', artifactId: 'p', threadId: 'a' } as const;
  const work = { id: 'work', kind: 'work' } as const;
  const at = (thread: string | undefined, document?: Location['document']): Location => ({
    thread,
    document,
  });

  it('opens the pane for another document in the same thread', () => {
    expect(opensDocument(at('a'), at('a', plan))).toBe(true);
    expect(opensDocument(at('a', work), at('a', plan))).toBe(true);
    expect(opensDocument(at(undefined), at(undefined, work))).toBe(true);
  });

  it('leaves the pane alone when moving to another thread, whatever its tabs', () => {
    expect(opensDocument(at('a'), at('b', plan))).toBe(false);
    expect(opensDocument(at('a', plan), at('b', plan))).toBe(false);
  });

  it('leaves the pane alone when the document stays or closes', () => {
    expect(opensDocument(at('a', plan), { ...at('a', plan), warpFilter: 'w' })).toBe(false);
    expect(opensDocument(at('a', plan), at('a'))).toBe(false);
  });
});
